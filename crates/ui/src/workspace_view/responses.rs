use super::{
    layout::{btn, column, row},
    *,
};
use gpui::StyledImage;
use serde_json::Value;
use std::{fmt::Write as _, sync::Arc};

pub(super) const DIFF: usize = 3;
pub(super) const TREE: usize = 4;
pub(super) const TIMELINE: usize = 5;
pub(super) const IMAGE: usize = 6;
pub(super) const QUERY: usize = 7;
pub(super) const INSPECT: usize = 8;
pub(super) const TEXT: usize = 9;
fn raster(bytes: &[u8]) -> Option<Arc<gpui::Image>> {
    let kind = image::guess_format(bytes).ok()?;
    let format = match kind {
        image::ImageFormat::Png => gpui::ImageFormat::Png,
        image::ImageFormat::Jpeg => gpui::ImageFormat::Jpeg,
        image::ImageFormat::WebP => gpui::ImageFormat::Webp,
        _ => return None,
    };
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(bytes), kind)
        .into_dimensions()
        .ok()?;
    if w == 0
        || h == 0
        || w.saturating_mul(h) > 8_000_000
        || bytes.windows(4).any(|s| s == b"acTL" || s == b"ANIM")
    {
        return None;
    }
    Some(Arc::new(gpui::Image::from_bytes(format, bytes.to_owned())))
}
fn jwt(text: &str) -> Option<String> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD as B64};
    let s = text.trim().trim_matches('"');
    let parts = s.split('.').collect::<Vec<_>>();
    if parts.len() != 3 {
        return None;
    }
    let parse = |s: &str| serde_json::from_slice::<Value>(&B64.decode(s).ok()?).ok();
    let header = parse(parts[0])?;
    let payload = parse(parts[1])?;
    if !header.is_object() || !payload.is_object() {
        return None;
    }
    let expiry = payload["exp"]
        .as_i64()
        .and_then(|n| time::OffsetDateTime::from_unix_timestamp(n).ok())
        .map(|date| {
            format!(
                "Expires {date} · {}",
                if date <= time::OffsetDateTime::now_utc() {
                    "expired"
                } else {
                    "not expired"
                }
            )
        })
        .unwrap_or_else(|| "No expiration time".into());
    Some(format!(
        "JWT · signature not verified\n{expiry}\n{header:#}\n{payload:#}"
    ))
}

#[derive(Clone)]
pub(super) struct Snapshot {
    body: Arc<str>,
    status: u16,
    partial: bool,
    binary: bool,
}

pub(super) struct Preview {
    image: Option<Arc<gpui::Image>>,
    jwt: Option<String>,
    text: Option<String>,
    snapshot: Snapshot,
    json: Option<Value>,
}

pub(super) fn preview(result: &ExecutionResponse) -> Preview {
    let bytes = &result.body;
    let partial = result.full_body.is_some();
    let binary = bytes.contains(&0)
        || std::str::from_utf8(bytes).is_err_and(|e| !partial || e.error_len().is_some());
    let json = if partial || binary {
        None
    } else {
        serde_json::from_slice::<Value>(bytes).ok()
    };
    let mut body = if binary {
        let mut text = String::from("Binary · first 4 KiB in hex\n");
        for (i, chunk) in bytes[..bytes.len().min(4096)].chunks(16).enumerate() {
            let _ = write!(text, "\n{:06x}   ", i * 16);
            for byte in chunk {
                let _ = write!(text, "{byte:02x} ");
            }
        }
        text
    } else if let Some(value) = &json {
        // A deeply nested document can expand dramatically when indented.
        let mut buffer = vec![0; (bytes.len() * 6 + 4096).min(2 * 1024 * 1024)];
        let mut cursor = std::io::Cursor::new(buffer.as_mut_slice());
        if serde_json::to_writer_pretty(&mut cursor, value).is_ok() {
            let len = cursor.position() as usize;
            buffer.truncate(len);
            String::from_utf8(buffer).expect("JSON is UTF-8")
        } else {
            String::from_utf8_lossy(bytes).into_owned()
        }
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    let mut text = None;
    if !partial && !binary && json.is_none() && body.trim_start().starts_with('<') {
        let html = result.headers.iter().any(|h| {
            h.name.eq_ignore_ascii_case("content-type") && h.value.to_lowercase().contains("html")
        }) || body.trim_start().to_ascii_lowercase().starts_with("<html");
        if let Some((pretty, plain)) = media::markup(bytes, html) {
            body = pretty;
            if html {
                text = Some(plain)
            }
        }
    }
    Preview {
        text,
        image: if binary && !partial {
            raster(bytes)
        } else {
            None
        },
        jwt: if !binary && !partial {
            jwt(&body)
        } else {
            None
        },
        snapshot: Snapshot {
            body: body.into(),
            status: result.status,
            partial,
            binary,
        },
        json,
    }
}

fn diff(old: &Snapshot, new: &Snapshot) -> String {
    let mut out = format!("HTTP {} → HTTP {}\n", old.status, new.status);
    if old.partial || new.partial {
        out.push_str("Partial response · comparing previews only\n");
    }
    if old.binary || new.binary {
        out.push_str("Binary comparison covers only the first 4 KiB\n");
    }
    out.push_str(&body_diff(&old.body, &new.body));
    out
}

pub(super) fn body_diff(old: &str, new: &str) -> String {
    let mut out = String::new();
    if old == new {
        out.push_str("No changes in the displayed body.");
        return out;
    }
    let diff = similar::TextDiff::configure()
        .timeout(Duration::from_millis(150))
        .diff_lines(old, new);
    let mut added = 0;
    let mut removed = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            _ => {}
        }
    }
    let _ = writeln!(out, "+{added} added   −{removed} removed\n");
    let delta = diff
        .unified_diff()
        .context_radius(2)
        .header("Previous", "Current")
        .to_string();
    let mut end = delta.len().min(512 * 1024);
    while !delta.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&delta[..end]);
    if end < delta.len() {
        out.push_str("\n… Diff limited to 512 KiB");
    }
    out
}

pub(super) struct Response {
    pub result: ExecutionResponse,
    pub snapshot: Snapshot,
    pub page: usize,
    pub environment: String,
    previous: Option<Snapshot>,
    pages: [Option<Code>; 10],
    image: Option<Arc<gpui::Image>>,
    lines: Vec<String>,
    pub historical: bool,
    generation: Uuid,
    comparing: bool,
    json: Option<Value>,
    tree: Option<Tree>,
}

impl Response {
    pub(super) fn document(&self) -> Option<&Value> {
        self.json.as_ref().map(std::borrow::Borrow::borrow)
    }
    pub fn new(
        result: ExecutionResponse,
        display: Preview,
        previous: Option<Snapshot>,
        environment: String,
        w: &mut Window,
        cx: &mut Cx,
    ) -> Self {
        let highlight = display.json.is_some() && display.snapshot.body.len() <= 256 * 1024;
        let pretty = code(display.snapshot.body.to_string(), highlight, w, cx);
        Self {
            result,
            snapshot: display.snapshot,
            page: 0,
            environment,
            previous,
            pages: [
                Some(pretty),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                display.jwt.map(|s| code(s, false, w, cx)),
                display.text.map(|s| code(s, false, w, cx)),
            ],
            image: display.image,
            lines: Vec::new(),
            historical: false,
            generation: Uuid::new_v4(),
            comparing: false,
            json: display.json,
            tree: None,
        }
    }
    pub(super) fn from_history(h: &session::Recent, w: &mut Window, cx: &mut Cx) -> Self {
        let result = ExecutionResponse {
            status: h.status,
            body: h.body.as_bytes().to_vec(),
            body_size: h.body.len() as u64,
            headers: vec![],
            headers_elapsed: Duration::ZERO,
            elapsed: Duration::from_millis(h.elapsed),
            full_body: None,
            dns: Duration::ZERO,
            connect: Duration::ZERO,
            details: String::new(),
        };
        let mut prepared = preview(&result);
        prepared.snapshot.partial = h.partial;
        let mut r = Self::new(
            result,
            prepared,
            None,
            if h.partial {
                "History · truncated preview"
            } else {
                "History · snapshot"
            }
            .into(),
            w,
            cx,
        );
        r.historical = true;
        r
    }
    pub fn supports(&self, page: usize) -> bool {
        match page {
            TREE => self
                .json
                .as_ref()
                .is_some_and(|j| j.is_object() || j.is_array()),
            DIFF => self.previous.is_some(),
            TIMELINE | 2 => !self.historical,
            IMAGE => self.image.is_some(),
            TEXT | INSPECT | QUERY => self.pages[page].is_some(),
            1 => !self.snapshot.binary,
            _ => true,
        }
    }
    pub fn copy(&self, cx: &App) -> Option<String> {
        if self.page == TIMELINE || self.page == IMAGE {
            return None;
        }
        if self.page == TREE {
            return Some(self.snapshot.body.to_string());
        }
        Some(self.pages[self.page].as_ref()?.read(cx).value().to_string())
    }

    pub fn content(&self, id: Uuid, cx: &Cx) -> gpui::Div {
        let box_ = column().flex_1().overflow_hidden();
        if self.page == IMAGE
            && let Some(image) = &self.image
        {
            return box_.child(
                gpui::img(image.clone())
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain),
            );
        }
        if self.page == TIMELINE {
            let r = &self.result;
            let mut list = column()
                .gap_2()
                .id("trace-details")
                .overflow_y_scroll()
                .p_2();
            let theme = Theme::default();
            for (name, duration, color) in [
                ("DNS", r.dns, theme.accent),
                (
                    "Connect + TLS",
                    r.connect.saturating_sub(r.dns),
                    theme.method_put,
                ),
                (
                    "Send → headers",
                    r.headers_elapsed.saturating_sub(r.connect),
                    theme.warning,
                ),
                (
                    "Download",
                    r.elapsed.saturating_sub(r.headers_elapsed),
                    theme.success,
                ),
                ("Total", r.elapsed, theme.text_primary),
            ] {
                let ratio =
                    (duration.as_secs_f32() / r.elapsed.as_secs_f32().max(0.000001)).clamp(0., 1.);
                list =
                    list.child(
                        row()
                            .child(div().w(px(118.)).child(name))
                            .child(
                                div().flex_1().rounded_sm().bg(theme.bg_elevated).child(
                                    div().w(relative(ratio)).h(px(6.)).rounded_sm().bg(color),
                                ),
                            )
                            .child(
                                div()
                                    .w(px(85.))
                                    .child(format!("{:.2} ms", duration.as_secs_f64() * 1000.)),
                            ),
                    );
            }
            return box_.child(
                list.child(div().text_xs().child(
                    "A reused connection may skip DNS and setup. Connect includes proxy and TLS.",
                ))
                .child(div().text_xs().child(r.details.clone())),
            );
        }
        if self.page == DIFF && !self.lines.is_empty() {
            let theme = Theme::default();
            return box_.child(
                gpui::uniform_list(
                    ("changes", self.generation.as_u128() as usize),
                    self.lines.len(),
                    cx.processor(move |v, range: std::ops::Range<usize>, _, _| {
                        let Some(r) = v.tab(id).and_then(|t| t.response.as_ref()) else {
                            return vec![];
                        };
                        range
                            .filter_map(|i| r.lines.get(i))
                            .map(|line| {
                                let color = match line.as_bytes().first() {
                                    Some(b'+') => theme.success,
                                    Some(b'-') => theme.danger,
                                    Some(b'@') => theme.accent_hover,
                                    _ => theme.text_primary,
                                };
                                div()
                                    .h(px(22.))
                                    .truncate()
                                    .text_xs()
                                    .text_color(color)
                                    .child(line.clone())
                            })
                            .collect()
                    }),
                )
                .size_full(),
            );
        }
        if self.page == TREE {
            let Some(tree) = self.tree.as_ref() else {
                return box_;
            };
            let list = gpui::uniform_list(
                ("json-tree", self.generation.as_u128() as usize),
                tree.rows.len(),
                cx.processor(move |v, range: std::ops::Range<usize>, _, cx| {
                    let Some(response) = v.tab(id).and_then(|t| t.response.as_ref()) else {
                        return vec![];
                    };
                    let Some(tree) = response.tree.as_ref() else {
                        return vec![];
                    };
                    range
                        .filter_map(|index| {
                            tree.rows.get(index).map(|node| node.render(id, index, cx))
                        })
                        .collect::<Vec<_>>()
                }),
            )
            .size_full();
            return box_.child(list);
        }
        let Some(editor) = &self.pages[self.page] else {
            return box_.child("Comparing responses…");
        };
        box_.child(
            Editor::new(editor)
                .readonly(true)
                .h(relative(1.))
                .aria_label("Response"),
        )
    }
}

impl InsomniaAppView {
    pub(super) fn compare_to(&mut self, old: &session::Recent, w: &mut Window, cx: &mut Cx) {
        let Some(id) = self.active else { return };
        let Some(r) = self.tab(id).and_then(|t| t.response.as_mut()) else {
            return self.note("Open a response first", false, cx);
        };
        let body = serde_json::from_str::<Value>(&old.body)
            .ok()
            .and_then(|v| serde_json::to_string_pretty(&v).ok())
            .unwrap_or_else(|| old.body.clone());
        r.previous = Some(Snapshot {
            body: body.into(),
            status: old.status,
            partial: old.partial,
            binary: old.body.contains('\0'),
        });
        r.generation = Uuid::new_v4();
        r.pages[DIFF] = None;
        r.lines.clear();
        r.comparing = false;
        self.response_page(id, DIFF, w, cx)
    }
    pub(super) fn query_xml(&mut self, path: String, w: &mut Window, cx: &mut Cx) {
        let Some(t) = self.current() else { return };
        let id = t.id;
        let Some(r) = &t.response else {
            return self.note("Open XML first", true, cx);
        };
        let bytes = r.result.body.clone();
        let generation = r.generation;
        cx.spawn_in(w, async move |this, cx| {
            let result = tokio::task::spawn_blocking(move || media::xpath(&bytes, &path))
                .await
                .unwrap_or_else(|_| Err("XPath interrupted".into()));
            let _ = this.update_in(cx, |v, w, cx| {
                let Some(r) = v
                    .tab(id)
                    .and_then(|t| t.response.as_mut())
                    .filter(|r| r.generation == generation)
                else {
                    return;
                };
                match result {
                    Ok(s) => {
                        r.pages[QUERY] = Some(code(s, false, w, cx));
                        r.page = QUERY;
                        cx.notify()
                    }
                    Err(e) => v.note(e, true, cx),
                }
            });
        })
        .detach()
    }
    pub(super) fn query_json(
        &mut self,
        path: &str,
        w: &mut Window,
        cx: &mut Cx,
    ) -> Result<(), String> {
        let id = self.active.ok_or("Open a request first")?;
        let r = self
            .tab(id)
            .and_then(|t| t.response.as_mut())
            .ok_or("Send a request first")?;
        let value = r.json.as_ref().ok_or("Open a complete JSON response")?;
        let parsed = serde_json_path::JsonPath::parse(path).map_err(|_| "Invalid JSONPath")?;
        let hits = parsed.query(value);
        let nodes = hits.all();
        let mut out = vec![0u8; 2 * 1024 * 1024];
        if nodes.len() > 5000 {
            return Err("Narrow the search to 5,000 results".into());
        }
        let mut writer = std::io::Cursor::new(out.as_mut_slice());
        serde_json::to_writer_pretty(&mut writer, &nodes)
            .map_err(|_| "Narrow the search to 2 MiB")?;
        let n = writer.position() as usize;
        out.truncate(n);
        r.pages[QUERY] = Some(code(
            String::from_utf8_lossy(&out).into_owned(),
            true,
            w,
            cx,
        ));
        r.page = QUERY;
        Ok(())
    }
    pub(super) fn response_page(&mut self, id: Uuid, page: usize, w: &mut Window, cx: &mut Cx) {
        let Some(r) = self.tab(id).and_then(|t| t.response.as_mut()) else {
            return;
        };
        if !r.supports(page) {
            return;
        }
        r.page = page;
        cx.notify();
        if matches!(page, IMAGE | TIMELINE) {
            return;
        }
        if page == TREE {
            if r.tree.is_none()
                && let Some(value) = &r.json
            {
                let mut tree = Tree::default();
                tree.open.insert(String::new());
                tree.rebuild(value);
                r.tree = Some(tree);
            }
            return;
        }
        if r.pages[page].is_some() {
            return;
        }
        let text = match page {
            1 => String::from_utf8_lossy(&r.result.body).into_owned(),
            2 => r
                .result
                .headers
                .iter()
                .map(|h| format!("{}: {}", h.name, h.value))
                .collect::<Vec<_>>()
                .join("\n"),
            DIFF if !r.comparing => {
                let Some(old) = r.previous.clone() else {
                    return;
                };
                let new = r.snapshot.clone();
                let generation = r.generation;
                r.comparing = true;
                cx.spawn_in(w, async move |this, cx| {
                    let text = tokio::task::spawn_blocking(move || diff(&old, &new))
                        .await
                        .unwrap_or_else(|_| "Could not compare responses".into());
                    let _ = this.update_in(cx, |v, w, cx| {
                        if let Some(r) = v.tab(id).and_then(|t| t.response.as_mut())
                            && r.generation == generation
                        {
                            r.comparing = false;
                            r.lines = text.lines().map(str::to_owned).collect();
                            r.pages[DIFF] = Some(code(text, false, w, cx));
                            cx.notify();
                        }
                    });
                })
                .detach();
                return;
            }
            _ => return,
        };
        r.pages[page] = Some(code(text, false, w, cx));
    }
}

#[derive(Default)]
struct Tree {
    open: HashSet<String>,
    rows: Vec<Node>,
    path_bytes: usize,
}

struct Node {
    path: String,
    depth: usize,
    label: String,
    branch: bool,
}

impl Tree {
    fn rebuild(&mut self, value: &Value) {
        self.rows.clear();
        self.path_bytes = 0;
        if !self.visit(value, "", "$", 0) {
            self.rows.push(Node {
                path: String::new(),
                depth: 0,
                label: "Tree limit reached · use Pretty for the full body".into(),
                branch: false,
            });
        }
    }
    fn visit(&mut self, value: &Value, parent: &str, key: &str, depth: usize) -> bool {
        if self.rows.len() >= 10_000 || self.path_bytes > 2 * 1024 * 1024 {
            return false;
        }
        let path = if depth == 0 {
            String::new()
        } else {
            format!("{parent}/{}", key.replace('~', "~0").replace('/', "~1"))
        };
        self.path_bytes += path.len();
        let (branch, preview) = match value {
            Value::Array(a) => (!a.is_empty(), format!("[{}]", a.len())),
            Value::Object(o) => (!o.is_empty(), format!("{{{}}}", o.len())),
            Value::String(s) => (
                false,
                format!("{:?}", s.chars().take(180).collect::<String>()),
            ),
            _ => (false, value.to_string()),
        };
        let expanded = branch && self.open.contains(&path);
        let arrow = if expanded {
            "▾"
        } else if branch {
            "▸"
        } else {
            "·"
        };
        let name = key
            .chars()
            .take(100)
            .collect::<String>()
            .replace(['\n', '\r'], " ");
        self.rows.push(Node {
            path: path.clone(),
            depth,
            label: format!("{arrow}  {name}   {preview}"),
            branch,
        });
        if !expanded {
            return true;
        }
        match value {
            Value::Array(a) => a
                .iter()
                .enumerate()
                .all(|(i, v)| self.visit(v, &path, &i.to_string(), depth + 1)),
            Value::Object(o) => o.iter().all(|(k, v)| self.visit(v, &path, k, depth + 1)),
            _ => true,
        }
    }
}

impl Node {
    fn render(&self, id: Uuid, index: usize, cx: &Cx) -> gpui::Div {
        let path = self.path.clone();
        let branch = self.branch;
        let theme = Theme::default();
        row()
            .h(px(30.))
            .pl(px(self.depth.min(9) as f32 * 12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .id(("node", index))
                    .text_color(if branch {
                        theme.accent_hover
                    } else {
                        theme.text_primary
                    })
                    .when(branch, |el| {
                        el.cursor_pointer().hover(move |el| el.bg(theme.bg_hover))
                    })
                    .child(self.label.clone())
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if branch
                            && let Some(r) = v.tab(id).and_then(|t| t.response.as_mut())
                            && let (Some(tree), Some(json)) = (&mut r.tree, &r.json)
                        {
                            if !tree.open.remove(&path) {
                                tree.open.insert(path.clone());
                            }
                            tree.rebuild(json);
                            cx.notify();
                        }
                    })),
            )
            .child(
                btn(
                    ("json-copy", index),
                    "Copy",
                    if branch {
                        "Copy JSON subtree"
                    } else {
                        "Copy JSON value"
                    },
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    let Some(r) = v.tab(id).and_then(|t| t.response.as_ref()) else {
                        return;
                    };
                    let Some(node) = r.tree.as_ref().and_then(|t| t.rows.get(index)) else {
                        return;
                    };
                    if let Some(value) = r.json.as_ref().and_then(|j| j.pointer(&node.path)) {
                        let text = value
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| value.to_string());
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        v.note("JSON value copied", false, cx);
                    }
                })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tree_handles_escaped_keys_and_lists() {
        let json = serde_json::json!({"a/b~": [1,2]});
        let mut tree = Tree::default();
        tree.open.insert(String::new());
        tree.rebuild(&json);
        assert_eq!(tree.rows.len(), 2);
        tree.open.insert("/a~1b~0".into());
        tree.rebuild(&json);
        assert_eq!(
            json.pointer(&tree.rows[3].path),
            Some(&serde_json::json!(2))
        );
    }
    #[test]
    fn token_inspector_marks_claims_unverified() {
        let text = jwt("e30.eyJleHAiOjB9.xyz").unwrap();
        assert!(text.contains("not verified") && text.contains("expired"));
        assert!(jwt("not a token").is_none());
    }
    #[test]
    fn diff_includes_status_and_both_sides() {
        let old = Snapshot {
            body: Arc::from("old\n"),
            status: 200,
            partial: false,
            binary: false,
        };
        let new = Snapshot {
            body: Arc::from("new\n"),
            status: 201,
            ..old.clone()
        };
        let output = diff(&old, &new);
        assert!(output.contains("-old") && output.contains("+new") && output.contains("201"));
    }
}
