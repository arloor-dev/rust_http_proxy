use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Toggled, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::ActiveTheme as _;
use gpui_component::Disableable as _;
use gpui_component::Sizable as _;
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::switch::Switch;

use crate::client::MitmClient;
use crate::format::format_bytes;
use crate::model::{
    BodyEdit, BodyOperation, FileStubRule, HeaderEdit, HeaderOp, RecordDetail, StubMatchResult, StubMatchType,
    StubMode, StubRule, StubRules, StubVerdictKind,
};
use crate::rules_util::{describe_verdict, exact_rule_url, parse_exact_url, regex_from_exact_url, summarize_match};
use crate::ui::scaled::{modal_max_size, mono_text_size, rpx};
use crate::ui::{a11y_heading, a11y_text, badge_pill};

const STATUS_PRESETS: &[u16] = &[200, 204, 400, 401, 403, 404, 500, 502];
const NO_BODY_STATUS: &[u16] = &[204, 205, 304];

#[derive(Clone, Debug)]
pub enum StubRulesEvent {
    Close,
    RulesChanged,
}

#[derive(Clone)]
struct DraggedStubRule {
    id: String,
    label: String,
}

impl Render for DraggedStubRule {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(theme.primary)
            .text_color(theme.primary_foreground)
            .text_xs()
            .shadow_md()
            .child(self.label.clone())
    }
}

struct HeaderRowInputs {
    enabled: bool,
    op: HeaderOp,
    name: Entity<InputState>,
    value: Entity<InputState>,
    note: Entity<InputState>,
    _subs: Vec<Subscription>,
}

struct BodyRowInputs {
    enabled: bool,
    op: BodyOperation,
    all: bool,
    find: Entity<EditorState>,
    value: Entity<EditorState>,
    _subs: Vec<Subscription>,
}

/// Raw editable values, rather than a sticky "an edit happened" flag. Keep invalid
/// intermediate input too, so it still participates in unsaved-change protection.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DraftSnapshot {
    enabled: bool,
    match_type: StubMatchType,
    mode: StubMode,
    note: String,
    matcher: String,
    status: String,
    upstream: String,
    body: String,
    request_headers: Vec<HeaderEdit>,
    response_headers: Vec<HeaderEdit>,
    body_edits: Vec<BodyEdit>,
}

#[derive(Clone)]
enum PendingSwitch {
    Close,
    Clear,
    NewBlank,
    SelectUi(StubRule),
    SelectFile(FileStubRule),
}

pub struct StubRulesView {
    client: MitmClient,
    rules: StubRules,
    loading: bool,
    busy: bool,
    list_busy: bool,
    error: Option<String>,
    notice: Option<String>,
    show_help: bool,
    only_active: bool,
    confirm_delete: bool,
    pending_switch: Option<PendingSwitch>,

    // URL probe tester
    probe_input: Entity<InputState>,
    probe_result: Option<StubMatchResult>,
    probe_error: Option<String>,
    probe_seq: u64,

    // Currently selected file rule (read-only) or UI rule draft
    selected_file: Option<FileStubRule>,
    editing_draft: bool,
    draft_id: String,
    draft_enabled: bool,
    draft_match_type: StubMatchType,
    draft_mode: StubMode,
    saved_draft: Option<DraftSnapshot>,

    // Draft form inputs
    note_input: Entity<InputState>,
    url_input: Entity<InputState>,
    regex_input: Entity<InputState>,
    status_input: Entity<InputState>,
    upstream_input: Entity<InputState>,
    body_editor: Entity<EditorState>,
    req_headers: Vec<HeaderRowInputs>,
    res_headers: Vec<HeaderRowInputs>,
    body_edits: Vec<BodyRowInputs>,

    // Initial prefill record if opened from Detail "创建 Stub"
    initial_record: Option<RecordDetail>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<StubRulesEvent> for StubRulesView {}

impl StubRulesView {
    pub fn new(client: MitmClient, record: Option<RecordDetail>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let probe_initial = record.as_ref().map(RecordDetail::full_url).unwrap_or_default();
        let probe_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入 URL 测试规则匹配与短路…")
                .clean_on_escape()
                .default_value(probe_initial)
        });
        let note_input = cx.new(|cx| InputState::new(window, cx).placeholder("添加备注（可选，最多 200 字）…"));
        let url_input = cx.new(|cx| InputState::new(window, cx).placeholder("https://api.example.com/api/profile"));
        let regex_input = cx.new(|cx| InputState::new(window, cx).placeholder(r"^https://api\.example\.com/v1/"));
        let status_input = cx.new(|cx| InputState::new(window, cx).placeholder("200").default_value("200"));
        let upstream_input = cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:9010"));
        let body_editor = cx.new(|cx| {
            EditorState::new(window, cx)
                .language("json")
                .soft_wrap(true)
                .line_number(true)
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(&probe_input, window, |this, _, ev: &InputEvent, _w, cx| {
            if matches!(ev, InputEvent::Change) {
                this.schedule_probe(cx);
            }
        }));
        for input in [&note_input, &url_input, &regex_input, &status_input, &upstream_input] {
            subs.push(cx.subscribe(input, |this, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) && this.editing_draft {
                    this.confirm_delete = false;
                    cx.notify();
                }
            }));
        }
        subs.push(cx.subscribe(&body_editor, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) && this.editing_draft {
                this.confirm_delete = false;
                cx.notify();
            }
        }));

        let mut view = Self {
            client,
            rules: StubRules::default(),
            loading: true,
            busy: false,
            list_busy: false,
            error: None,
            notice: None,
            show_help: false,
            only_active: false,
            confirm_delete: false,
            pending_switch: None,
            probe_input,
            probe_result: None,
            probe_error: None,
            probe_seq: 0,
            selected_file: None,
            editing_draft: false,
            draft_id: String::new(),
            draft_enabled: true,
            draft_match_type: StubMatchType::Regex,
            draft_mode: StubMode::Headers,
            saved_draft: None,
            note_input,
            url_input,
            regex_input,
            status_input,
            upstream_input,
            body_editor,
            req_headers: Vec::new(),
            res_headers: Vec::new(),
            body_edits: Vec::new(),
            initial_record: record.clone(),
            _subs: subs,
        };

        if let Some(rec) = &record {
            let prefilled = draft_from_record(rec);
            view.apply_rule_to_form(&prefilled, false, window, cx);
        }
        view.load_rules(true, window, cx);
        view
    }

    fn load_rules(&mut self, is_initial: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.loading = true;
        self.error = None;
        cx.notify();
        let client = self.client.clone();
        let initial_record = if is_initial { self.initial_record.clone() } else { None };
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.get_stubs().await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.loading = false;
                    match res {
                        Ok(Ok(loaded)) => {
                            if let Some(rec) = initial_record {
                                let target_auth = rec.summary.authority.to_ascii_lowercase();
                                let target_path = rec.summary.path.clone();
                                if let Some(existing) = loaded.ui.iter().find(|r| {
                                    r.match_type == StubMatchType::Exact
                                        && r.authority.eq_ignore_ascii_case(&target_auth)
                                        && r.path == target_path
                                }) {
                                    let existing_clone = existing.clone();
                                    this.apply_rule_to_form(&existing_clone, false, window, cx);
                                    this.notice = Some("该地址已有 UI 规则，已为你打开".to_owned());
                                }
                            }
                            this.rules = loaded;
                            this.schedule_probe(cx);
                        }
                        Ok(Err(err)) | Err(err) => {
                            this.error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn schedule_probe(&mut self, cx: &mut Context<Self>) {
        let url = self.probe_input.read(cx).value().trim().to_owned();
        self.probe_seq += 1;
        let seq = self.probe_seq;
        if url.is_empty() {
            self.probe_result = None;
            self.probe_error = None;
            cx.notify();
            return;
        }
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(220)).await;
                client.match_stubs(&url).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.probe_seq != seq {
                    return;
                }
                match res {
                    Ok(Ok(result)) => {
                        this.probe_result = Some(result);
                        this.probe_error = None;
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.probe_result = None;
                        this.probe_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn make_header_row(&self, edit: &HeaderEdit, window: &mut Window, cx: &mut Context<Self>) -> HeaderRowInputs {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Header 名称")
                .default_value(edit.name.clone())
        });
        let value = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("值（可为空）")
                .default_value(edit.value.clone())
        });
        let note = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("注释（可选）")
                .default_value(edit.note.clone())
        });
        let subs = [&name, &value, &note]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) && this.editing_draft {
                        this.confirm_delete = false;
                        cx.notify();
                    }
                })
            })
            .collect();
        HeaderRowInputs {
            _subs: subs,
            enabled: edit.enabled,
            op: edit.op,
            name,
            value,
            note,
        }
    }

    fn apply_rule_to_form(&mut self, rule: &StubRule, dirty: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_file = None;
        self.editing_draft = true;
        self.draft_id = rule.id.clone();
        self.draft_enabled = rule.enabled;
        self.draft_match_type = rule.match_type;
        self.draft_mode = if rule.mode == StubMode::ModHeader {
            StubMode::Headers
        } else {
            rule.mode
        };
        let url_val = if rule.match_type == StubMatchType::Exact && !rule.authority.is_empty() {
            exact_rule_url(&rule.authority, &rule.path)
        } else {
            String::new()
        };
        self.note_input
            .update(cx, |s, cx| s.set_value(rule.note.clone(), window, cx));
        self.url_input.update(cx, |s, cx| s.set_value(url_val, window, cx));
        self.regex_input
            .update(cx, |s, cx| s.set_value(rule.url_pattern.clone(), window, cx));
        self.status_input
            .update(cx, |s, cx| s.set_value(rule.status.unwrap_or(200).to_string(), window, cx));
        self.upstream_input
            .update(cx, |s, cx| s.set_value(rule.upstream.clone().unwrap_or_default(), window, cx));
        self.body_editor
            .update(cx, |s, cx| s.set_value(rule.body.clone(), window, cx));
        self.req_headers = rule
            .request_headers
            .iter()
            .map(|e| self.make_header_row(e, window, cx))
            .collect();
        self.res_headers = rule
            .response_headers
            .iter()
            .map(|e| self.make_header_row(e, window, cx))
            .collect();
        self.body_edits = rule
            .response_body_edits
            .iter()
            .map(|edit| self.make_body_row(edit, window, cx))
            .collect();
        self.saved_draft = if dirty { None } else { Some(self.draft_snapshot(cx)) };
        self.confirm_delete = false;
        self.error = None;
        cx.notify();
    }

    fn apply_pending(&mut self, action: PendingSwitch, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_switch = None;
        match action {
            PendingSwitch::Close => cx.emit(StubRulesEvent::Close),
            PendingSwitch::Clear => {
                self.editing_draft = false;
                self.selected_file = None;
                self.saved_draft = None;
                self.error = None;
                cx.notify();
            }
            PendingSwitch::NewBlank => {
                let blank = blank_rule();
                self.apply_rule_to_form(&blank, false, window, cx);
            }
            PendingSwitch::SelectUi(rule) => {
                self.apply_rule_to_form(&rule, false, window, cx);
            }
            PendingSwitch::SelectFile(file) => {
                self.editing_draft = false;
                self.selected_file = Some(file);
                self.saved_draft = None;
                self.error = None;
                cx.notify();
            }
        }
    }

    fn guard_switch(&mut self, action: PendingSwitch, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.is_dirty(cx) {
            self.pending_switch = Some(action);
            cx.notify();
            return;
        }
        self.apply_pending(action, window, cx);
    }

    fn draft_snapshot(&self, cx: &App) -> DraftSnapshot {
        let headers = |rows: &[HeaderRowInputs]| {
            rows.iter()
                .map(|row| HeaderEdit {
                    enabled: row.enabled,
                    op: row.op,
                    name: row.name.read(cx).value().to_string(),
                    value: if row.op == HeaderOp::Remove {
                        String::new()
                    } else {
                        row.value.read(cx).value().to_string()
                    },
                    note: row.note.read(cx).value().to_string(),
                })
                .collect()
        };
        DraftSnapshot {
            enabled: self.draft_enabled,
            match_type: self.draft_match_type,
            mode: self.draft_mode,
            note: self.note_input.read(cx).value().to_string(),
            matcher: if self.draft_match_type == StubMatchType::Exact {
                self.url_input.read(cx).value().to_string()
            } else {
                self.regex_input.read(cx).value().to_string()
            },
            status: if self.draft_mode == StubMode::Response {
                self.status_input.read(cx).value().to_string()
            } else {
                String::new()
            },
            upstream: if self.draft_mode == StubMode::Upstream {
                self.upstream_input.read(cx).value().to_string()
            } else {
                String::new()
            },
            body: if self.draft_mode == StubMode::Response {
                self.body_editor.read(cx).value().to_string()
            } else {
                String::new()
            },
            request_headers: headers(&self.req_headers),
            response_headers: headers(&self.res_headers),
            body_edits: self.collect_body_edits(cx),
        }
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.editing_draft
            && self
                .saved_draft
                .as_ref()
                .is_none_or(|saved| *saved != self.draft_snapshot(cx))
    }

    fn collect_headers(rows: &[HeaderRowInputs], cx: &App) -> Vec<HeaderEdit> {
        rows.iter()
            .map(|row| HeaderEdit {
                enabled: row.enabled,
                op: row.op,
                name: row.name.read(cx).value().trim().to_owned(),
                value: if row.op == HeaderOp::Remove {
                    String::new()
                } else {
                    row.value.read(cx).value().to_string()
                },
                note: row.note.read(cx).value().trim().to_owned(),
            })
            .collect()
    }

    fn build_rule_payload(&self, cx: &App) -> Result<StubRule, String> {
        let (authority, path, url_pattern) = match self.draft_match_type {
            StubMatchType::Exact => {
                let raw = self.url_input.read(cx).value().to_string();
                let parsed = parse_exact_url(&raw)?;
                (parsed.authority, parsed.path, String::new())
            }
            StubMatchType::Regex => {
                let pattern = self.regex_input.read(cx).value().trim().to_owned();
                if pattern.is_empty() {
                    return Err("URL 正则不能为空".to_owned());
                }
                (String::new(), String::new(), pattern)
            }
        };
        let status_val = if self.draft_mode == StubMode::Response {
            let parsed: u16 = self
                .status_input
                .read(cx)
                .value()
                .trim()
                .parse()
                .map_err(|_| "状态码必须是 200~599 之间的整数".to_owned())?;
            if !(200..=599).contains(&parsed) {
                return Err("状态码必须是 200~599 之间的整数".to_owned());
            }
            Some(parsed)
        } else {
            Some(200)
        };
        let upstream = if self.draft_mode == StubMode::Upstream {
            let val = self.upstream_input.read(cx).value().trim().to_owned();
            if val.is_empty() {
                return Err("请填写替代上游 URL".to_owned());
            }
            Some(val)
        } else {
            None
        };
        let body = if self.draft_mode == StubMode::Response {
            self.body_editor.read(cx).value().to_string()
        } else {
            String::new()
        };
        Ok(StubRule {
            id: self.draft_id.clone(),
            note: self.note_input.read(cx).value().trim().to_owned(),
            enabled: self.draft_enabled,
            mode: self.draft_mode,
            match_type: self.draft_match_type,
            authority,
            path,
            url_pattern,
            body,
            status: status_val,
            upstream,
            request_headers: Self::collect_headers(&self.req_headers, cx),
            response_headers: Self::collect_headers(&self.res_headers, cx),
            response_body_edits: self.collect_body_edits(cx),
        })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing_draft || self.busy {
            return;
        }
        let payload = match self.build_rule_payload(cx) {
            Ok(p) => p,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        let is_update = !payload.id.is_empty();
        self.busy = true;
        self.error = None;
        cx.notify();

        let client = self.client.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.save_stub(&payload).await }).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    match res {
                        Ok(Ok(saved)) => {
                            if let Some(slot) = this.rules.ui.iter_mut().find(|r| r.id == saved.id) {
                                *slot = saved.clone();
                            } else {
                                this.rules.ui.push(saved.clone());
                            }
                            this.apply_rule_to_form(&saved, false, window, cx);
                            this.notice = Some(if is_update {
                                "已保存，后续请求立即生效".to_owned()
                            } else {
                                "已创建，后续请求立即生效".to_owned()
                            });
                            this.schedule_probe(cx);
                            cx.emit(StubRulesEvent::RulesChanged);
                        }
                        Ok(Err(err)) | Err(err) => {
                            this.error = Some(err.to_string());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn delete_draft(&mut self, cx: &mut Context<Self>) {
        if self.draft_id.is_empty() || self.busy {
            return;
        }
        let id = self.draft_id.clone();
        self.busy = true;
        self.error = None;
        cx.notify();
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.delete_stub(&id).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match res {
                    Ok(Ok(())) => {
                        this.rules.ui.retain(|r| r.id != this.draft_id);
                        this.editing_draft = false;
                        this.draft_id.clear();
                        this.saved_draft = None;
                        this.confirm_delete = false;
                        this.notice = Some("规则已删除".to_owned());
                        this.schedule_probe(cx);
                        cx.emit(StubRulesEvent::RulesChanged);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_rule(&mut self, rule: StubRule, cx: &mut Context<Self>) {
        if self.list_busy {
            return;
        }
        let mut updated = rule;
        updated.enabled = !updated.enabled;
        self.list_busy = true;
        self.error = None;
        cx.notify();
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.save_stub(&updated).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.list_busy = false;
                match res {
                    Ok(Ok(saved)) => {
                        if let Some(slot) = this.rules.ui.iter_mut().find(|r| r.id == saved.id) {
                            *slot = saved.clone();
                        }
                        if this.editing_draft && this.draft_id == saved.id {
                            this.draft_enabled = saved.enabled;
                        }
                        this.schedule_probe(cx);
                        cx.emit(StubRulesEvent::RulesChanged);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn move_rule_to(&mut self, id: &str, target: usize, cx: &mut Context<Self>) {
        if self.list_busy || !self.probe_input.read(cx).value().trim().is_empty() {
            return;
        }
        let Some(index) = self.rules.ui.iter().position(|r| r.id == id) else {
            return;
        };
        if target >= self.rules.ui.len() || target == index {
            return;
        }
        let previous = self.rules.ui.clone();
        let item = self.rules.ui.remove(index);
        self.rules.ui.insert(target, item);
        let ids: Vec<String> = self.rules.ui.iter().map(|r| r.id.clone()).collect();
        self.list_busy = true;
        self.error = None;
        cx.notify();

        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let res = crate::runtime::spawn(async move { client.reorder_stubs(&ids).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.list_busy = false;
                match res {
                    Ok(Ok(())) => {
                        cx.emit(StubRulesEvent::RulesChanged);
                    }
                    Ok(Err(err)) | Err(err) => {
                        this.rules.ui = previous;
                        this.error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn duplicate_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editing_draft {
            return;
        }
        let mut copy = match self.build_rule_payload(cx) {
            Ok(r) => r,
            Err(_) => StubRule {
                id: String::new(),
                note: self.note_input.read(cx).value().trim().to_owned(),
                enabled: true,
                mode: self.draft_mode,
                match_type: self.draft_match_type,
                authority: String::new(),
                path: String::new(),
                url_pattern: self.regex_input.read(cx).value().to_string(),
                body: self.body_editor.read(cx).value().to_string(),
                status: self.status_input.read(cx).value().trim().parse().ok(),
                upstream: Some(self.upstream_input.read(cx).value().to_string()),
                request_headers: Self::collect_headers(&self.req_headers, cx),
                response_headers: Self::collect_headers(&self.res_headers, cx),
                response_body_edits: self.collect_body_edits(cx),
            },
        };
        copy.id.clear();
        if !copy.note.is_empty() {
            copy.note = format!("{} (副本)", copy.note).chars().take(200).collect();
        }
        self.apply_rule_to_form(&copy, true, window, cx);
        self.notice = Some("已复制为新规则草稿，请修改匹配条件后保存".to_owned());
    }

    fn format_json_body(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.body_editor.read(cx).value().trim().to_owned();
        if raw.is_empty() {
            return;
        }
        match serde_json::from_str::<serde_json::Value>(&raw).and_then(|v| serde_json::to_string_pretty(&v)) {
            Ok(formatted) => {
                self.body_editor.update(cx, |s, cx| s.set_value(formatted, window, cx));

                self.error = None;
                self.notice = Some("JSON 已格式化".to_owned());
            }
            Err(_) => {
                self.error = Some("Body 不是合法 JSON，无法自动格式化".to_owned());
            }
        }
        cx.notify();
    }

    fn add_json_content_type(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.make_header_row(
            &HeaderEdit {
                enabled: true,
                op: HeaderOp::Set,
                note: String::new(),
                name: "content-type".to_owned(),
                value: "application/json; charset=utf-8".to_owned(),
            },
            window,
            cx,
        );
        self.res_headers.push(row);

        cx.notify();
    }

    fn shadowed_by_file(&self, rule: &StubRule) -> bool {
        if rule.mode == StubMode::Headers || rule.match_type != StubMatchType::Exact {
            return false;
        }
        self.rules
            .file
            .iter()
            .any(|f| f.authority.eq_ignore_ascii_case(&rule.authority) && f.path == rule.path)
    }
}

impl Render for StubRulesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let dark = theme.is_dark();
        let max_size = modal_max_size(window);

        let probing = !self.probe_input.read(cx).value().trim().is_empty();
        let reorderable = !self.list_busy && !probing;
        let ui_ids: Vec<String> = self.rules.ui.iter().map(|r| r.id.clone()).collect();
        let verdict_map: HashMap<String, (String, bool, StubVerdictKind)> = self
            .probe_result
            .as_ref()
            .map(|res| {
                res.verdicts
                    .iter()
                    .map(|v| {
                        let d = describe_verdict(v, &ui_ids);
                        (v.id.clone(), (d.text, d.active, v.verdict))
                    })
                    .collect()
            })
            .unwrap_or_default();

        let is_hidden =
            |id: &str| self.only_active && verdict_map.get(id).map(|(_, active, _)| !*active).unwrap_or(false);
        let visible_file: Vec<FileStubRule> = self.rules.file.iter().filter(|r| !is_hidden(&r.id)).cloned().collect();
        let enabled_ui_count = self.rules.ui.iter().filter(|r| r.enabled).count();
        let visible_ui_count = self.rules.ui.iter().filter(|r| !is_hidden(&r.id)).count();
        let hidden_count = (self.rules.file.len() - visible_file.len()) + (self.rules.ui.len() - visible_ui_count);

        let draft_index = if !self.draft_id.is_empty() {
            self.rules.ui.iter().position(|r| r.id == self.draft_id)
        } else {
            None
        };

        div()
            .id("stub-rules-dialog")
            .role(Role::Dialog)
            .aria_label("Stub 规则管理")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let ks = &event.keystroke;
                if (ks.modifiers.platform || ks.modifiers.control)
                    && ks.key.eq_ignore_ascii_case("s")
                {
                    if this.editing_draft && (this.is_dirty(cx) || this.draft_id.is_empty()) {
                        this.save(window, cx);
                    }
                } else if ks.key == "escape" {
                    if this.pending_switch.is_some() {
                        this.pending_switch = None;
                        cx.notify();
                    } else if this.editing_draft || this.selected_file.is_some() {
                        this.guard_switch(PendingSwitch::Clear, window, cx);
                    } else {
                        this.guard_switch(PendingSwitch::Close, window, cx);
                    }
                }
            }))
            .flex()
            .flex_col()
            .w(rpx(1080.))
            .h(rpx(720.))
            .max_w(max_size.width)
            .max_h(max_size.height)
            .bg(theme.background)
            .border_1()
            .border_color(border)
            .rounded(px(10.))
            .shadow_lg()
            .overflow_hidden()
            .child(
                // Dialog header
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .px(px(16.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                a11y_heading("stub-title", 1, "Stub 规则")
                                    .flex_none()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .child(div().min_w_0().text_xs().text_color(muted).child(a11y_text(
                                "stub-subtitle",
                                "按顺序拦截 HTTPS 请求：返回静态响应、转发到替代上游，或修改 Header / 正文",
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Button::new("stub-help-btn")
                                    .small()
                                    .aria_expanded(self.show_help)
                                    .when(self.show_help, |b| b.primary())
                                    .when(!self.show_help, |b| b.outline())
                                    .label("执行顺序与短路规则")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.show_help = !this.show_help;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("stub-close-btn")
                                    .ghost()
                                    .small()
                                    .label("×")
                                    .accessibility_label("关闭 Stub 规则")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.guard_switch(PendingSwitch::Close, window, cx);
                                    })),
                            ),
                    ),
            )
            .when(self.show_help, |el| {
                el.child(
                    div()
                        .id("stub-help-panel")
                        .role(Role::Note)
                        .aria_label("执行顺序与短路规则说明")
                        .px(px(16.))
                        .py(px(10.))
                        .bg(theme.secondary.opacity(0.6))
                        .border_b_1()
                        .border_color(border)
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .text_xs()
                        .text_color(muted)
                        .child(a11y_text(
                            "stub-help-1",
                            "1. 顺序：先配置文件规则，再按列表自上而下执行 UI 规则；配置文件规则命中后，UI 规则仍会继续执行。",
                        ))
                        .child(a11y_text(
                            "stub-help-2",
                            "2. 响应来源与短路：第一条命中的「静态响应 / 替代上游」决定响应，后面再命中的同类规则整条跳过并标记为被屏蔽。",
                        ))
                        .child(a11y_text(
                            "stub-help-3",
                            "3. 叠加：「原始服务」规则从不短路，命中即按顺序累积执行 Header / 正文修改。",
                        ))
                        .child(a11y_text(
                            "stub-help-4",
                            "4. 测试 URL：在左上角输入 URL 可实时查看每条规则的生效状态；清空测试 URL 后可拖动排序。",
                        )),
                )
            })
            .when(self.pending_switch.is_some(), |el| {
                el.child(
                    div()
                        .id("stub-discard-warning")
                        .role(Role::Alert)
                        .px(px(16.))
                        .py(px(8.))
                        .bg(theme.warning.opacity(0.18))
                        .border_b_1()
                        .border_color(border)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .child(div().flex_1().min_w_0().text_sm().child(a11y_text(
                            "stub-discard-text",
                            "当前规则有尚未保存的更改，离开后这些修改将丢失。",
                        )))
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .gap(px(6.))
                                .child(
                                    Button::new("stub-discard-cancel")
                                        .small()
                                        .label("继续编辑")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.pending_switch = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("stub-discard-ok")
                                        .danger()
                                        .small()
                                        .label("放弃修改")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if let Some(act) = this.pending_switch.clone() {
                                                this.apply_pending(act, window, cx);
                                            }
                                        })),
                                ),
                        ),
                )
            })
            .child(
                // Two-column layout: rule list (left) + editor (right)
                div()
                    .flex_1()
                    .flex()
                    .overflow_hidden()
                    .child(self.render_left_list(
                        &visible_file,
                        &verdict_map,
                        &ui_ids,
                        probing,
                        reorderable,
                        enabled_ui_count,
                        visible_ui_count,
                        hidden_count,
                        dark,
                        cx,
                    ))
                    .child(self.render_right_editor(draft_index, probing, reorderable, window, cx)),
            )
    }
}

impl StubRulesView {
    #[allow(clippy::too_many_arguments)]
    fn render_left_list(
        &self, visible_file: &[FileStubRule], verdict_map: &HashMap<String, (String, bool, StubVerdictKind)>,
        ui_ids: &[String], probing: bool, reorderable: bool, enabled_ui_count: usize, visible_ui_count: usize,
        hidden_count: usize, dark: bool, cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let active_bg = theme.accent;

        div()
            .id("stub-left-pane")
            .role(Role::Navigation)
            .aria_label("Stub 规则列表栏")
            .w(rpx(370.))
            .flex_none()
            .border_r_1()
            .border_color(border)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                // Toolbar: probe input + refresh + new
                div()
                    .p(px(10.))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.probe_input)
                                .small()
                                .cleanable(true)
                                .aria_label("测试匹配 URL")
                                .accessibility_id("input-stub-probe"),
                        ),
                    )
                    .child(
                        Button::new("stub-refresh")
                            .small()
                            .ghost()
                            .disabled(self.loading || self.list_busy)
                            .label("↻")
                            .accessibility_label("刷新规则列表")
                            .tooltip("刷新规则列表")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.load_rules(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("stub-new")
                            .primary()
                            .small()
                            .disabled(self.loading)
                            .label("+ 新建")
                            .accessibility_label("新建 Stub 规则")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.guard_switch(PendingSwitch::NewBlank, window, cx);
                            })),
                    ),
            )
            .when(probing, |el| {
                el.child(
                    div()
                        .id("stub-probe-summary")
                        .role(Role::Status)
                        .px(px(10.))
                        .py(px(8.))
                        .bg(theme.secondary.opacity(0.6))
                        .border_b_1()
                        .border_color(border)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(match (&self.probe_error, &self.probe_result) {
                            (Some(err), _) => div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(a11y_text("stub-probe-err", err.clone()))
                                .into_any_element(),
                            (None, Some(res)) => div()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .child(a11y_text("stub-probe-match", summarize_match(res, ui_ids))),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.))
                                                .child(
                                                    Switch::new("stub-only-active")
                                                        .xsmall()
                                                        .checked(self.only_active)
                                                        .accessibility_label("只看生效规则")
                                                        .on_change(cx.listener(|this, checked, _, cx| {
                                                            this.only_active = *checked;
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(div().text_xs().text_color(muted).child("只看生效")),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(muted)
                                        .truncate()
                                        .child(a11y_text("stub-probe-url", res.url.clone())),
                                )
                                .into_any_element(),
                            (None, None) => div()
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("stub-probe-calc", "正在计算…"))
                                .into_any_element(),
                        }),
                )
            })
            .child(
                div()
                    .id("stub-rules-list-scroll")
                    .role(Role::List)
                    .aria_label("Stub 规则列表")
                    .flex_1()
                    .overflow_y_scrollbar()
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .when(self.loading, |el| {
                        el.child(
                            div()
                                .id("stub-loading")
                                .role(Role::Status)
                                .p(px(16.))
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("stub-loading-text", "正在加载…")),
                        )
                    })
                    .when(!self.loading && self.rules.file.is_empty() && self.rules.ui.is_empty(), |el| {
                        el.child(
                            div()
                                .id("stub-list-empty")
                                .role(Role::Status)
                                .p(px(16.))
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("stub-list-empty-text", "还没有规则，点击右上角「+ 新建」开始")),
                        )
                    })
                    .when(!visible_file.is_empty(), |el| {
                        el.child(
                            a11y_heading(
                                "stub-file-heading",
                                2,
                                format!("配置文件 · {} 条 · 只读", visible_file.len()),
                            )
                            .px(px(4.))
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(muted),
                        )
                        .children(visible_file.iter().map(|rule| {
                            let selected = self.selected_file.as_ref().map(|f| f.id == rule.id).unwrap_or(false);
                            let verdict = verdict_map.get(&rule.id).cloned();
                            let dimmed = verdict.as_ref().map(|(_, a, _)| !*a).unwrap_or(false);
                            let url_text = exact_rule_url(&rule.authority, &rule.path);
                            let rule_click = rule.clone();
                            let item_label = format!("配置文件规则 {} · {}", url_text, rule.mode.label());
                            div()
                                .id(SharedString::from(format!("stub-file-{}", rule.id)))
                                .role(Role::Button)
                                .aria_toggled(if selected { Toggled::True } else { Toggled::False })
                                .aria_label(item_label)
                                .px(px(8.))
                                .py(px(7.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(if selected { theme.primary } else { border })
                                .when(selected, |d| d.bg(active_bg))
                                .when(dimmed, |d| d.opacity(0.5))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.guard_switch(PendingSwitch::SelectFile(rule_click.clone()), window, cx);
                                }))
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .child(badge_pill("F", theme.secondary, muted))
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .flex()
                                        .flex_col()
                                        .gap(px(3.))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(gpui::FontWeight::MEDIUM)
                                                .truncate()
                                                .child(url_text),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap(px(4.))
                                                .child(mode_pill(rule.mode, rule.status, dark))
                                                .when(!rule.headers.is_empty(), |d| {
                                                    d.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .child(format!("响应头 {}", rule.headers.len())),
                                                    )
                                                }),
                                        )
                                        .when_some(verdict, |d, (text, active, _)| {
                                            d.child(verdict_badge(&text, active, theme))
                                        }),
                                )
                        }))
                    })
                    .when(visible_ui_count > 0, |el| {
                        el.child(
                            a11y_heading(
                                "stub-ui-heading",
                                2,
                                format!(
                                    "UI 规则 · {}/{} 已启用 · {}",
                                    enabled_ui_count,
                                    self.rules.ui.len(),
                                    if probing {
                                        "清空测试 URL 后可排序"
                                    } else {
                                        "可拖动排序"
                                    }
                                ),
                            )
                            .px(px(4.))
                            .pt(px(4.))
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(muted),
                        )
                        .children(self.rules.ui.iter().enumerate().filter_map(|(index, rule)| {
                            let hidden = self.only_active
                                && verdict_map
                                    .get(&rule.id)
                                    .map(|(_, active, _)| !*active)
                                    .unwrap_or(false);
                            if hidden {
                                return None;
                            }
                            let selected = self.editing_draft && self.draft_id == rule.id;
                            let verdict = verdict_map.get(&rule.id).cloned();
                            let dimmed = !rule.enabled || verdict.as_ref().map(|(_, a, _)| !*a).unwrap_or(false);
                            let req_cnt = rule.request_headers.iter().filter(|h| h.enabled).count();
                            let res_cnt = rule.response_headers.iter().filter(|h| h.enabled).count();
                            let body_cnt = rule.response_body_edits.iter().filter(|edit| edit.enabled).count();
                            let shadowed = self.probe_result.is_none() && self.shadowed_by_file(rule);
                            let label_text = if rule.match_type == StubMatchType::Regex {
                                rule.url_pattern.clone()
                            } else {
                                exact_rule_url(&rule.authority, &rule.path)
                            };
                            let rule_click = rule.clone();
                            let rule_toggle = rule.clone();
                            let rule_summary = format!(
                                "规则 {} {} · {}{}{}",
                                index + 1,
                                label_text,
                                rule.mode.label(),
                                if rule.enabled { "" } else { "（已停用）" },
                                if rule.note.is_empty() {
                                    String::new()
                                } else {
                                    format!(" · {}", rule.note)
                                }
                            );
                            let sw_label = format!("启用规则 {} {}", index + 1, label_text);
                            let drag_payload = DraggedStubRule {
                                id: rule.id.clone(),
                                label: format!("规则 {} · {}", index + 1, label_text),
                            };

                            let row = div()
                                .id(SharedString::from(format!("stub-ui-{}", rule.id)))
                                .role(Role::ListItem)
                                .px(px(8.))
                                .py(px(7.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(if selected { theme.primary } else { border })
                                .when(selected, |d| d.bg(active_bg))
                                .when(dimmed, |d| d.opacity(0.55))
                                .when(reorderable, |d| {
                                    d.on_drag(drag_payload, |drag, _, _, cx| cx.new(|_| drag.clone()))
                                        .on_drop(cx.listener(move |this, dragged: &DraggedStubRule, _, cx| {
                                            this.move_rule_to(&dragged.id, index, cx);
                                        }))
                                })
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("stub-ui-sel-{}", rule.id)))
                                        .role(Role::Button)
                                        .aria_toggled(if selected { Toggled::True } else { Toggled::False })
                                        .aria_label(rule_summary)
                                        .flex_1()
                                        .min_w_0()
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.guard_switch(PendingSwitch::SelectUi(rule_click.clone()), window, cx);
                                        }))
                                        .flex()
                                        .items_start()
                                        .gap(px(8.))
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted)
                                                .w(px(22.))
                                                .child(format!("{}", index + 1)),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .overflow_hidden()
                                                .flex()
                                                .flex_col()
                                                .gap(px(3.))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(gpui::FontWeight::MEDIUM)
                                                        .truncate()
                                                        .child(label_text),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .flex_wrap()
                                                        .items_center()
                                                        .gap(px(4.))
                                                        .child(mode_pill(rule.mode, rule.status, dark))
                                                        .when(rule.match_type == StubMatchType::Regex, |d| {
                                                            d.child(badge_pill("正则", theme.secondary, muted))
                                                        })
                                                        .when(req_cnt > 0, |d| {
                                                            d.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(muted)
                                                                    .child(format!("请求头 {req_cnt}")),
                                                            )
                                                        })
                                                        .when(res_cnt > 0, |d| {
                                                            d.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(muted)
                                                                    .child(format!("响应头 {res_cnt}")),
                                                            )
                                                        })
                                                        .when(body_cnt > 0, |d| {
                                                            d.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(muted)
                                                                    .child(format!("正文 {body_cnt}")),
                                                            )
                                                        })
                                                        .when(shadowed, |d| {
                                                            d.child(badge_pill(
                                                                "被配置文件屏蔽",
                                                                theme.warning.opacity(0.2),
                                                                theme.warning,
                                                            ))
                                                        }),
                                                )
                                                .when(!rule.note.is_empty(), |d| {
                                                    d.child(
                                                        div()
                                                            .text_xs()
                                                            .text_color(muted)
                                                            .truncate()
                                                            .child(rule.note.clone()),
                                                    )
                                                })
                                                .when_some(verdict, |d, (text, active, _)| {
                                                    d.child(verdict_badge(&text, active, theme))
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation();
                                        })
                                        .child(
                                            Switch::new(SharedString::from(format!("stub-sw-{}", rule.id)))
                                                .xsmall()
                                                .checked(rule.enabled)
                                                .disabled(self.list_busy)
                                                .accessibility_label(sw_label)
                                                .on_change(cx.listener(move |this, _, _, cx| {
                                                    this.toggle_rule(rule_toggle.clone(), cx);
                                                })),
                                        ),
                                );
                            Some(row)
                        }))
                    })
                    .when(hidden_count > 0, |el| {
                        el.child(
                            div()
                                .p(px(8.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("stub-hidden-count", format!("已隐藏 {hidden_count} 条未生效的规则")))
                                .child(
                                    Button::new("stub-show-all")
                                        .xsmall()
                                        .ghost()
                                        .label("全部显示")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.only_active = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
    }

    fn render_right_editor(
        &self, draft_index: Option<usize>, probing: bool, reorderable: bool, _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (muted, dark, danger, success) = {
            let t = cx.theme();
            (t.muted_foreground, t.is_dark(), t.danger, t.success)
        };

        div()
            .id("stub-right-pane")
            .role(Role::Region)
            .aria_label("Stub 规则编辑区")
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .when_some(self.error.clone(), |el, err| {
                el.child(
                    div()
                        .id("stub-error")
                        .role(Role::Alert)
                        .px(px(14.))
                        .py(px(8.))
                        .bg(danger.opacity(0.15))
                        .text_color(danger)
                        .text_xs()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(a11y_text("stub-error-text", err))
                        .child(
                            Button::new("stub-err-x")
                                .xsmall()
                                .ghost()
                                .label("×")
                                .accessibility_label("关闭错误提示")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.error = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .when_some(self.notice.clone(), |el, msg| {
                el.child(
                    div()
                        .id("stub-notice")
                        .role(Role::Status)
                        .px(px(14.))
                        .py(px(8.))
                        .bg(success.opacity(0.15))
                        .text_color(success)
                        .text_xs()
                        .child(a11y_text("stub-notice-text", msg)),
                )
            })
            .child(if let Some(file) = &self.selected_file {
                self.render_file_rule_view(file, dark, cx).into_any_element()
            } else if self.editing_draft {
                self.render_draft_form(draft_index, probing, reorderable, cx)
                    .into_any_element()
            } else {
                div()
                    .id("stub-editor-empty")
                    .role(Role::Status)
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.))
                    .p(px(24.))
                    .child(
                        div()
                            .text_sm()
                            .text_color(muted)
                            .child(a11y_text("stub-editor-empty-text", "从左侧选择规则进行编辑，或")),
                    )
                    .child(
                        Button::new("stub-empty-new")
                            .primary()
                            .small()
                            .disabled(self.loading)
                            .label("+ 新建规则")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.guard_switch(PendingSwitch::NewBlank, window, cx);
                            })),
                    )
                    .into_any_element()
            })
    }

    fn render_file_rule_view(&self, file: &FileStubRule, dark: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let url_text = exact_rule_url(&file.authority, &file.path);

        div()
            .id("stub-file-view")
            .role(Role::Region)
            .aria_label("配置文件规则详情")
            .flex_1()
            .overflow_y_scrollbar()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        a11y_heading("stub-file-view-title", 2, "配置文件规则")
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD),
                    )
                    .child(badge_pill("只读", theme.secondary, muted))
                    .child(mode_pill(file.mode, file.status, dark)),
            )
            .child(
                div()
                    .p(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(border)
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(a11y_text("stub-file-match-lbl", "匹配请求（精确匹配，忽略 query）")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(a11y_text("stub-file-match-url", url_text)),
                    ),
            )
            .when_some(file.upstream.as_ref(), |el, upstream| {
                let text = serde_json::to_string_pretty(upstream).unwrap_or_default();
                el.child(
                    div()
                        .p(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(border)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("stub-file-up-lbl", "替代上游配置")),
                        )
                        .child(div().text_xs().child(a11y_text("stub-file-up-val", text))),
                )
            })
            .when_some(file.body.as_ref(), |el, body| {
                el.child(
                    div()
                        .p(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(border)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("stub-file-body-lbl", "静态响应 Body")),
                        )
                        .child(div().text_xs().child(a11y_text(
                            "stub-file-body-val",
                            if body.is_empty() {
                                "(empty)".to_owned()
                            } else {
                                body.clone()
                            },
                        ))),
                )
            })
            .when(!file.headers.is_empty(), |el| {
                el.child(
                    div()
                        .p(px(10.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(border)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted)
                                .child(a11y_text("stub-file-hdrs-lbl", "响应头")),
                        )
                        .children(file.headers.iter().enumerate().map(|(i, (k, v))| {
                            div()
                                .text_xs()
                                .child(a11y_text(SharedString::from(format!("stub-file-hdr-{i}")), format!("{k}: {v}")))
                        })),
                )
            })
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(a11y_text("stub-file-hint", "修改 --mitm-stub-config-file 指定的 YAML 并重启代理后生效。")),
            )
    }

    fn render_draft_form(
        &self, draft_index: Option<usize>, probing: bool, reorderable: bool, cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let dirty = self.is_dirty(cx);
        let (border, muted, secondary, warning, danger) = {
            let t = cx.theme();
            (t.border, t.muted_foreground, t.secondary, t.warning, t.danger)
        };
        let title = match draft_index {
            Some(idx) => format!("规则 {}", idx + 1),
            None => "新建规则".to_owned(),
        };
        let url_validation = if self.draft_match_type == StubMatchType::Exact {
            let val = self.url_input.read(cx).value().to_string();
            if val.trim().is_empty() {
                None
            } else {
                Some(parse_exact_url(&val))
            }
        } else {
            None
        };
        let body_bytes = if self.draft_mode == StubMode::Response {
            self.body_editor.read(cx).value().len()
        } else {
            0
        };
        let current_status: u16 = self.status_input.read(cx).value().trim().parse().unwrap_or(200);
        let has_ct = self
            .res_headers
            .iter()
            .any(|h| h.enabled && h.name.read(cx).value().trim().eq_ignore_ascii_case("content-type"));
        let shadowed = self
            .build_rule_payload(cx)
            .map(|r| self.shadowed_by_file(&r))
            .unwrap_or(false);
        let total_ui = self.rules.ui.len();

        div()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                // Editor head
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        a11y_heading("stub-draft-title", 2, title)
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .whitespace_nowrap(),
                    )
                    .when(!self.draft_id.is_empty() && !self.draft_enabled, |d| {
                        d.child(badge_pill("已停用", secondary, muted))
                    })
                    .child(
                        div().flex_1().child(
                            Input::new(&self.note_input)
                                .small()
                                .aria_label("规则备注")
                                .accessibility_id("input-stub-note"),
                        ),
                    )
                    .when_some(draft_index, |el, idx| {
                        let id_up = self.draft_id.clone();
                        let id_dn = self.draft_id.clone();
                        el.when(total_ui > 1, |d| {
                            d.child(
                                Button::new("stub-move-up")
                                    .xsmall()
                                    .outline()
                                    .disabled(!reorderable || idx == 0)
                                    .tooltip(if probing {
                                        "清空测试 URL 后可排序"
                                    } else {
                                        "上移优先级"
                                    })
                                    .label("↑")
                                    .accessibility_label("上移规则优先级")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if idx > 0 {
                                            this.move_rule_to(&id_up, idx - 1, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("stub-move-dn")
                                    .xsmall()
                                    .outline()
                                    .disabled(!reorderable || idx + 1 >= total_ui)
                                    .tooltip(if probing {
                                        "清空测试 URL 后可排序"
                                    } else {
                                        "下移优先级"
                                    })
                                    .label("↓")
                                    .accessibility_label("下移规则优先级")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.move_rule_to(&id_dn, idx + 1, cx);
                                    })),
                            )
                        })
                    })
                    .when(!self.draft_id.is_empty(), |el| {
                        el.child(
                            Button::new("stub-dup")
                                .xsmall()
                                .outline()
                                .disabled(self.busy)
                                .label("复制")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.duplicate_current(window, cx);
                                })),
                        )
                        .child(if self.confirm_delete {
                            div()
                                .flex()
                                .gap(px(4.))
                                .child(
                                    Button::new("stub-del-confirm")
                                        .xsmall()
                                        .danger()
                                        .disabled(self.busy)
                                        .label("确认删除")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.delete_draft(cx);
                                        })),
                                )
                                .child(
                                    Button::new("stub-del-cancel")
                                        .xsmall()
                                        .ghost()
                                        .label("取消")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_delete = false;
                                            cx.notify();
                                        })),
                                )
                                .into_any_element()
                        } else {
                            Button::new("stub-del")
                                .xsmall()
                                .danger()
                                .ghost()
                                .disabled(self.busy)
                                .label("删除")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_delete = true;
                                    cx.notify();
                                }))
                                .into_any_element()
                        })
                    }),
            )
            .child(
                // Scrollable form body
                div()
                    .id("stub-form-scroll")
                    .flex_1()
                    .overflow_y_scrollbar()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .when(shadowed, |el| {
                        el.child(
                            div()
                                .id("stub-shadowed-warn")
                                .role(Role::Alert)
                                .p(px(10.))
                                .rounded(px(6.))
                                .bg(warning.opacity(0.18))
                                .text_xs()
                                .text_color(warning)
                                .child(a11y_text(
                                    "stub-shadowed-warn-text",
                                    "配置文件中有相同地址的规则，它总是先决定响应，此规则（含 Header / 正文修改）会被整条跳过。如只需修改 Header / 正文，请把响应来源改为「原始服务」。",
                                )),
                        )
                    })
                    .child(
                        // Match request section
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        a11y_heading("stub-match-heading", 3, "匹配请求")
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(4.))
                                            .child(
                                                Button::new("match-exact")
                                                    .xsmall()
                                                    .label("URL")
                                                    .toggled(self.draft_match_type == StubMatchType::Exact)
                                                    .accessibility_label("按 URL 精确匹配")
                                                    .when(
                                                        self.draft_match_type == StubMatchType::Exact,
                                                        |b| b.primary(),
                                                    )
                                                    .when(
                                                        self.draft_match_type != StubMatchType::Exact,
                                                        |b| b.outline(),
                                                    )
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        if this.draft_match_type != StubMatchType::Exact {
                                                            this.draft_match_type = StubMatchType::Exact;

                                                            cx.notify();
                                                        }
                                                    })),
                                            )
                                            .child(
                                                Button::new("match-regex")
                                                    .xsmall()
                                                    .label("正则")
                                                    .toggled(self.draft_match_type == StubMatchType::Regex)
                                                    .accessibility_label("按正则表达式匹配")
                                                    .when(
                                                        self.draft_match_type == StubMatchType::Regex,
                                                        |b| b.primary(),
                                                    )
                                                    .when(
                                                        self.draft_match_type != StubMatchType::Regex,
                                                        |b| b.outline(),
                                                    )
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        if this.draft_match_type != StubMatchType::Regex {
                                                            this.draft_match_type = StubMatchType::Regex;
                                                            if this.regex_input.read(cx).value().trim().is_empty() {
                                                                let seed = regex_from_exact_url(
                                                                    this.url_input.read(cx).value().as_ref(),
                                                                );
                                                                if !seed.is_empty() {
                                                                    this.regex_input.update(cx, |s, cx| {
                                                                        s.set_value(seed, window, cx)
                                                                    });
                                                                }
                                                            }

                                                            cx.notify();
                                                        }
                                                    })),
                                            ),
                                    ),
                            )
                            .child(if self.draft_match_type == StubMatchType::Exact {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        Input::new(&self.url_input)
                                            .small()
                                            .aria_label("匹配 URL")
                                            .accessibility_id("input-stub-url"),
                                    )
                                    .child(match url_validation {
                                        Some(Err(err)) => div()
                                            .id("stub-url-err")
                                            .role(Role::Alert)
                                            .text_xs()
                                            .text_color(danger)
                                            .child(a11y_text("stub-url-err-text", err))
                                            .into_any_element(),
                                        Some(Ok(parsed)) => div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(a11y_text(
                                                "stub-url-hint",
                                                if parsed.ignored_query {
                                                    "匹配该域名和路径的所有请求方法；query 和 # 部分不参与匹配，已忽略。"
                                                } else {
                                                    "匹配该域名和路径的所有请求方法，忽略 query。"
                                                },
                                            ))
                                            .into_any_element(),
                                        None => div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(a11y_text(
                                                "stub-url-hint",
                                                "填写完整 https:// 地址，匹配域名与路径（忽略 query）。",
                                            ))
                                            .into_any_element(),
                                    })
                                    .into_any_element()
                            } else {
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.))
                                    .child(
                                        Input::new(&self.regex_input)
                                            .small()
                                            .aria_label("匹配 URL 正则表达式")
                                            .accessibility_id("input-stub-regex"),
                                    )
                                    .child(div().text_xs().text_color(muted).child(a11y_text(
                                        "stub-regex-hint",
                                        "匹配完整 HTTPS URL（含 query，默认 :443 省略），Rust 正则语法，可用 (?i) 忽略大小写。",
                                    )))
                                    .into_any_element()
                            }),
                    )
                    .child(
                        // Response source section
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        a11y_heading("stub-resp-heading", 3, "响应来源")
                                            .text_sm()
                                            .font_weight(gpui::FontWeight::SEMIBOLD),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .gap(px(4.))
                                            .children([
                                                (StubMode::Response, "mode-resp"),
                                                (StubMode::Upstream, "mode-up"),
                                                (StubMode::Headers, "mode-hdr"),
                                            ].into_iter().map(|(mode, id)| {
                                                let active = self.draft_mode == mode;
                                                Button::new(id)
                                                    .xsmall()
                                                    .label(mode.label())
                                                    .toggled(active)
                                                    .when(active, |b| b.primary())
                                                    .when(!active, |b| b.outline())
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.draft_mode = mode;

                                                        cx.notify();
                                                    }))
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(a11y_text("stub-mode-hint", self.draft_mode.hint())),
                            )
                            .when(self.draft_mode == StubMode::Response, |el| {
                                el.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(6.))
                                                .child(div().text_xs().text_color(muted).child("状态码"))
                                                .child(
                                                    div().w(px(76.)).child(
                                                        Input::new(&self.status_input)
                                                            .small()
                                                            .aria_label("静态响应状态码")
                                                            .accessibility_id("input-stub-status"),
                                                    ),
                                                )
                                                .children(STATUS_PRESETS.iter().map(|&code| {
                                                    let is_cur = current_status == code;
                                                    Button::new(SharedString::from(format!("st-pre-{code}")))
                                                        .xsmall()
                                                        .label(code.to_string())
                                                        .toggled(is_cur)
                                                        .accessibility_label(format!("状态码 {code}"))
                                                        .when(is_cur, |b| b.primary())
                                                        .when(!is_cur, |b| b.outline())
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            this.status_input.update(cx, |s, cx| {
                                                                s.set_value(code.to_string(), window, cx)
                                                            });

                                                            cx.notify();
                                                        }))
                                                })),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(muted)
                                                        .child(a11y_text(
                                                            "stub-body-size",
                                                            format!(
                                                                "响应正文 · {}（最大 1 MiB）",
                                                                format_bytes(body_bytes as u64)
                                                            ),
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .gap(px(4.))
                                                        .when(!has_ct, |d| {
                                                            d.child(
                                                                Button::new("stub-add-json-ct")
                                                                    .xsmall()
                                                                    .outline()
                                                                    .label("+ JSON 响应头")
                                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                                        this.add_json_content_type(window, cx);
                                                                    })),
                                                            )
                                                        })
                                                        .child(
                                                            Button::new("stub-fmt-json")
                                                                .xsmall()
                                                                .outline()
                                                                .label("格式化 JSON")
                                                                .on_click(cx.listener(|this, _, window, cx| {
                                                                    this.format_json_body(window, cx);
                                                                })),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .h(rpx(170.))
                                                .child(
                                                    Editor::new(&self.body_editor)
                                                        .h(rpx(170.))
                                                        .text_size(mono_text_size(cx))
                                                        .aria_label("静态响应正文"),
                                                ),
                                        ),
                                )
                            })
                            .when(self.draft_mode == StubMode::Upstream, |el| {
                                el.child(
                                    Input::new(&self.upstream_input)
                                        .small()
                                        .aria_label("替代上游地址")
                                        .accessibility_id("input-stub-upstream"),
                                )
                            }),
                    )
                    .child(self.render_body_editor(cx))
                    .child(self.render_header_editor("请求头", true, cx))
                    .child(self.render_header_editor("响应头", false, cx))
                    .child(div().text_xs().text_color(muted).child(a11y_text(
                        "stub-headers-help",
                        "增加：追加同名值；覆盖：替换全部同名值；删除：移除全部同名值。Host、Content-Length 等传输层 Header 不可修改。",
                    ))),
            )
            .child(
                // Footer bar
                div()
                    .px(px(14.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("stub-dirty-status")
                            .role(Role::Status)
                            .text_xs()
                            .text_color(if dirty || self.draft_id.is_empty() {
                                warning
                            } else {
                                muted
                            })
                            .child(a11y_text(
                                "stub-dirty-text",
                                if self.draft_id.is_empty() {
                                    "● 未保存的新规则"
                                } else if dirty {
                                    "● 有未保存的修改"
                                } else {
                                    "已保存"
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .when(!self.draft_id.is_empty() && dirty, |d| {
                                d.child(
                                    Button::new("stub-revert")
                                        .small()
                                        .outline()
                                        .disabled(self.busy)
                                        .label("撤销修改")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            if let Some(saved) = this
                                                .rules
                                                .ui
                                                .iter()
                                                .find(|r| r.id == this.draft_id)
                                                .cloned()
                                            {
                                                this.apply_rule_to_form(&saved, false, window, cx);
                                            }
                                        })),
                                )
                            })
                            .child(
                                Button::new("stub-save")
                                    .primary()
                                    .small()
                                    .loading(self.busy)
                                    .disabled(
                                        self.busy || (!self.draft_id.is_empty() && !dirty),
                                    )
                                    .tooltip("Ctrl/⌘ + S")
                                    .label(if self.busy {
                                        "保存中…"
                                    } else if self.draft_id.is_empty() {
                                        "创建规则"
                                    } else {
                                        "保存"
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(window, cx);
                                    })),
                            ),
                    ),
            )
    }

    fn make_body_row(&mut self, edit: &BodyEdit, window: &mut Window, cx: &mut Context<Self>) -> BodyRowInputs {
        let find = cx.new(|cx| {
            EditorState::new(window, cx)
                .soft_wrap(true)
                .default_value(edit.find.clone())
        });
        let value = cx.new(|cx| {
            EditorState::new(window, cx)
                .soft_wrap(true)
                .line_number(true)
                .default_value(edit.value.clone())
        });
        let subs = [&find, &value]
            .into_iter()
            .map(|editor| {
                cx.subscribe(editor, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) && this.editing_draft {
                        cx.notify();
                    }
                })
            })
            .collect();
        BodyRowInputs {
            _subs: subs,
            enabled: edit.enabled,
            op: edit.op,
            all: edit.all,
            find,
            value,
        }
    }

    fn collect_body_edits(&self, cx: &App) -> Vec<BodyEdit> {
        self.body_edits
            .iter()
            .map(|row| BodyEdit {
                enabled: row.enabled,
                op: row.op,
                all: row.all,
                find: row.find.read(cx).value().to_string(),
                value: row.value.read(cx).value().to_string(),
            })
            .collect()
    }

    fn render_body_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().border;
        let muted = cx.theme().muted_foreground;
        div()
            .id("stub-body-edits")
            .role(Role::Region)
            .aria_label("响应正文修改")
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(a11y_heading("stub-body-edits-heading", 3, "响应正文修改").text_sm())
                    .child(
                        Button::new("body-edit-add")
                            .xsmall()
                            .outline()
                            .label("+ 添加操作")
                            .accessibility_label("添加响应正文修改操作")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let row = this.make_body_row(
                                    &BodyEdit {
                                        enabled: true,
                                        op: BodyOperation::InsertAfter,
                                        all: false,
                                        find: "<head>".into(),
                                        value: String::new(),
                                    },
                                    window,
                                    cx,
                                );
                                this.body_edits.push(row);

                                cx.notify();
                            })),
                    ),
            )
            .child(div().text_xs().text_color(muted).child(a11y_text(
                "stub-body-edits-hint",
                "按顺序处理 UTF-8 文本；查找为区分大小写的字面文本，默认只修改第一处。插入会保留锚点。",
            )))
            .children(self.body_edits.iter().enumerate().map(|(idx, row)| {
                let anchored = matches!(
                    row.op,
                    BodyOperation::Replace | BodyOperation::InsertBefore | BodyOperation::InsertAfter
                );
                let num = idx + 1;
                div()
                    .id(SharedString::from(format!("body-edit-row-{idx}")))
                    .role(Role::Group)
                    .aria_label(format!("响应正文操作 {num}"))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(8.))
                    .border_1()
                    .border_color(border)
                    .rounded(px(4.))
                    .when(!row.enabled, |d| d.opacity(0.55))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                Switch::new(SharedString::from(format!("body-enabled-{idx}")))
                                    .xsmall()
                                    .checked(row.enabled)
                                    .accessibility_label(format!("启用第 {num} 条正文修改操作"))
                                    .on_change(cx.listener(move |this, checked, _, cx| {
                                        this.body_edits[idx].enabled = *checked;
                                        cx.notify();
                                    })),
                            )
                            .children(
                                [
                                    (BodyOperation::Replace, "替换"),
                                    (BodyOperation::InsertBefore, "之前插入"),
                                    (BodyOperation::InsertAfter, "之后插入"),
                                    (BodyOperation::Prepend, "首部追加"),
                                    (BodyOperation::Append, "尾部追加"),
                                ]
                                .into_iter()
                                .map(|(op, label)| {
                                    Button::new(SharedString::from(format!("body-op-{idx}-{op:?}")))
                                        .xsmall()
                                        .label(label)
                                        .toggled(row.op == op)
                                        .accessibility_label(format!("第 {num} 条正文操作方式：{label}"))
                                        .when(row.op == op, |b| b.primary())
                                        .when(row.op != op, |b| b.outline())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.body_edits[idx].op = op;
                                            cx.notify();
                                        }))
                                }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("body-up-{idx}")))
                                    .xsmall()
                                    .outline()
                                    .label("↑")
                                    .accessibility_label(format!("上移第 {num} 条正文操作"))
                                    .disabled(idx == 0)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if idx > 0 {
                                            this.body_edits.swap(idx, idx - 1);
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("body-down-{idx}")))
                                    .xsmall()
                                    .outline()
                                    .label("↓")
                                    .accessibility_label(format!("下移第 {num} 条正文操作"))
                                    .disabled(idx + 1 == self.body_edits.len())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if idx + 1 < this.body_edits.len() {
                                            this.body_edits.swap(idx, idx + 1);
                                            cx.notify();
                                        }
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("body-delete-{idx}")))
                                    .xsmall()
                                    .ghost()
                                    .danger()
                                    .label("×")
                                    .accessibility_label(format!("删除第 {num} 条正文操作"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.body_edits.remove(idx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(anchored, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(div().text_xs().child("查找文本 / 锚点"))
                                .child(
                                    Switch::new(SharedString::from(format!("body-all-{idx}")))
                                        .xsmall()
                                        .label("所有匹配")
                                        .checked(row.all)
                                        .accessibility_label(format!("第 {num} 条正文操作匹配所有出现"))
                                        .on_change(cx.listener(move |this, checked, _, cx| {
                                            this.body_edits[idx].all = *checked;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            Editor::new(&row.find)
                                .h(rpx(55.))
                                .text_size(mono_text_size(cx))
                                .aria_label(format!("第 {num} 条正文操作查找文本")),
                        )
                    })
                    .child(div().text_xs().child(if row.op == BodyOperation::Replace {
                        "替换内容（留空即删除）"
                    } else {
                        "插入内容"
                    }))
                    .child(
                        Editor::new(&row.value)
                            .h(rpx(130.))
                            .text_size(mono_text_size(cx))
                            .aria_label(format!(
                                "第 {num} 条正文操作{}",
                                if row.op == BodyOperation::Replace { "替换内容" } else { "插入内容" }
                            )),
                    )
            }))
            .child(div().text_xs().text_color(muted).child(a11y_text(
                "stub-body-edits-note",
                "支持 gzip / deflate / br / zstd；最多缓冲 4 MiB、10 秒。二进制、SSE、分段响应或超限时保留原文。脚本需符合页面 CSP；保存后请完整刷新页面。",
            )))
    }

    fn render_header_editor(&self, title: &str, is_req: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let border = theme.border;
        let muted = theme.muted_foreground;
        let rows = if is_req { &self.req_headers } else { &self.res_headers };
        let enabled_cnt = rows.iter().filter(|r| r.enabled).count();
        let prefix = if is_req { "req" } else { "res" };

        div()
            .id(SharedString::from(format!("stub-hdr-sec-{prefix}")))
            .role(Role::Region)
            .aria_label(title.to_owned())
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(10.))
            .rounded(px(6.))
            .border_1()
            .border_color(border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                a11y_heading(format!("stub-hdr-heading-{prefix}"), 3, title.to_owned())
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD),
                            )
                            .when(!rows.is_empty(), |d| {
                                d.child(div().text_xs().text_color(muted).child(a11y_text(
                                    SharedString::from(format!("stub-hdr-cnt-{prefix}")),
                                    format!("{enabled_cnt}/{}", rows.len()),
                                )))
                            }),
                    )
                    .child(
                        Button::new(SharedString::from(format!("hdr-add-{prefix}")))
                            .xsmall()
                            .outline()
                            .label("+ 添加")
                            .accessibility_label(format!("添加{title}修改"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let row = this.make_header_row(
                                    &HeaderEdit {
                                        enabled: true,
                                        op: HeaderOp::Set,
                                        note: String::new(),
                                        name: String::new(),
                                        value: String::new(),
                                    },
                                    window,
                                    cx,
                                );
                                if is_req {
                                    this.req_headers.push(row);
                                } else {
                                    this.res_headers.push(row);
                                }

                                cx.notify();
                            })),
                    ),
            )
            .children(rows.iter().enumerate().map(|(idx, row)| {
                let is_remove = row.op == HeaderOp::Remove;
                let num = idx + 1;
                div()
                    .id(SharedString::from(format!("hdr-row-{prefix}-{idx}")))
                    .role(Role::Group)
                    .aria_label(format!("第 {num} 条{title}修改"))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .when(!row.enabled, |d| d.opacity(0.55))
                    .child(
                        Switch::new(SharedString::from(format!("hdr-en-{prefix}-{idx}")))
                            .xsmall()
                            .checked(row.enabled)
                            .accessibility_label(format!("启用第 {num} 条{title}修改"))
                            .on_change(cx.listener(move |this, checked, _, cx| {
                                let list = if is_req {
                                    &mut this.req_headers
                                } else {
                                    &mut this.res_headers
                                };
                                if let Some(item) = list.get_mut(idx) {
                                    item.enabled = *checked;

                                    cx.notify();
                                }
                            })),
                    )
                    .child(div().flex().gap(px(2.)).children(
                        [HeaderOp::Set, HeaderOp::Add, HeaderOp::Remove].into_iter().map(|op| {
                            let active = row.op == op;
                            Button::new(SharedString::from(format!("hdr-op-{prefix}-{idx}-{:?}", op)))
                                .xsmall()
                                .label(op.label())
                                .toggled(active)
                                .accessibility_label(format!("第 {num} 条{title}操作：{}", op.label()))
                                .when(active, |b| b.primary())
                                .when(!active, |b| b.outline())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    let list = if is_req {
                                        &mut this.req_headers
                                    } else {
                                        &mut this.res_headers
                                    };
                                    if let Some(item) = list.get_mut(idx) {
                                        item.op = op;

                                        cx.notify();
                                    }
                                }))
                        }),
                    ))
                    .child(
                        div().w(rpx(140.)).flex_none().child(
                            Input::new(&row.name)
                                .xsmall()
                                .aria_label(format!("第 {num} 条{title}名称")),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&row.value)
                                .xsmall()
                                .disabled(is_remove)
                                .aria_label(format!("第 {num} 条{title}值")),
                        ),
                    )
                    .child(
                        div().w(rpx(110.)).flex_none().child(
                            Input::new(&row.note)
                                .xsmall()
                                .aria_label(format!("第 {num} 条{title}备注")),
                        ),
                    )
                    .child(
                        Button::new(SharedString::from(format!("hdr-rm-{prefix}-{idx}")))
                            .xsmall()
                            .ghost()
                            .danger()
                            .label("×")
                            .accessibility_label(format!("删除第 {num} 条{title}修改"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let list = if is_req {
                                    &mut this.req_headers
                                } else {
                                    &mut this.res_headers
                                };
                                if idx < list.len() {
                                    list.remove(idx);

                                    cx.notify();
                                }
                            })),
                    )
            }))
    }
}

fn blank_rule() -> StubRule {
    StubRule {
        id: String::new(),
        note: String::new(),
        enabled: true,
        mode: StubMode::Headers,
        match_type: StubMatchType::Regex,
        authority: String::new(),
        path: String::new(),
        url_pattern: String::new(),
        body: String::new(),
        status: Some(200),
        upstream: None,
        request_headers: Vec::new(),
        response_headers: Vec::new(),
        response_body_edits: Vec::new(),
    }
}

fn draft_from_record(record: &RecordDetail) -> StubRule {
    let status = record
        .summary
        .status
        .filter(|&s| (200..=599).contains(&s))
        .unwrap_or(200);
    let reusable_body = !record.response_body_truncated
        && record.response_body_image.is_none()
        && record.response_body.len() <= 1024 * 1024;
    let content_type = record
        .response_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone());
    StubRule {
        id: String::new(),
        note: String::new(),
        enabled: true,
        mode: StubMode::Response,
        match_type: StubMatchType::Exact,
        authority: record.summary.authority.clone(),
        path: record.summary.path.clone(),
        url_pattern: String::new(),
        body: if reusable_body && !NO_BODY_STATUS.contains(&status) {
            record.response_body.clone()
        } else {
            String::new()
        },
        status: Some(status),
        upstream: None,
        request_headers: Vec::new(),
        response_body_edits: Vec::new(),
        response_headers: content_type
            .map(|ct| {
                vec![HeaderEdit {
                    enabled: true,
                    op: HeaderOp::Set,
                    note: String::new(),
                    name: "content-type".to_owned(),
                    value: ct,
                }]
            })
            .unwrap_or_default(),
    }
}

fn mode_pill(mode: StubMode, status: Option<u16>, dark: bool) -> impl IntoElement {
    let (bg, fg) = match mode {
        StubMode::Response => crate::ui::status_colors(Some(200), dark),
        StubMode::Upstream => crate::ui::status_colors(Some(302), dark),
        StubMode::Headers | StubMode::ModHeader => crate::ui::status_colors(Some(400), dark),
    };
    let text = if mode == StubMode::Response {
        format!("{} {}", mode.label(), status.unwrap_or(200))
    } else {
        mode.label().to_owned()
    };
    badge_pill(text, bg, fg)
}

fn verdict_badge(text: &str, active: bool, theme: &gpui_component::Theme) -> impl IntoElement {
    let (bg, fg) = if active {
        (theme.success.opacity(0.18), theme.success)
    } else {
        (theme.secondary, theme.muted_foreground)
    };
    badge_pill(text.to_owned(), bg, fg)
}
