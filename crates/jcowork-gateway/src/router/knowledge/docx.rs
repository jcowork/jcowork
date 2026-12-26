//! Render Feishu blocks in document order. Tables use a narrow HTML subset
//! inside Markdown because GFM cannot represent merged cells or column widths.
mod snapshot;
use super::*;
type Map = BTreeMap<String, Value>;

fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or_default()
}
fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
fn text(s: &str, html: bool) -> String {
    let s = escape(s);
    if html {
        return s.replace('\n', "<br>");
    }
    let mut out = String::new();
    for c in s.chars() {
        if "$\\*_`[]|~#!".contains(c) {
            out.push('\\')
        }
        if c == '\n' {
            out.push_str("  ")
        }
        out.push(c)
    }
    out
}
fn inline(v: &Value, html: bool) -> String {
    let mut out = String::new();
    for el in array(v, "elements") {
        let run = &el["text_run"];
        let mut value = if run.is_object() {
            text(field(run, "content"), html)
        } else if el["mention_doc"].is_object() {
            text(field(&el["mention_doc"], "title"), html)
        } else if el["equation"].is_object() {
            // Feishu stores TeX, often with a trailing newline. Escaping it as
            // ordinary Markdown destroys commands and subscripts.
            let tex = field(&el["equation"], "content")
                .trim()
                .replace(['\n', '\r'], " ");
            if tex.is_empty() {
                continue;
            }
            if html {
                format!("<span class=\"math-inline\">{}</span>", escape(&tex))
            } else {
                if out.ends_with('$') {
                    out.push(' ')
                }
                format!("${tex}$")
            }
        } else if el["mention_user"].is_object() {
            format!("@{}", text(field(&el["mention_user"], "user_id"), html))
        } else {
            String::new()
        };
        let style = &run["text_element_style"];
        for (key, tag, md) in [
            ("inline_code", "code", "`"),
            ("bold", "strong", "**"),
            ("italic", "em", "*"),
            ("strikethrough", "del", "~~"),
            ("underline", "u", ""),
        ] {
            if style[key] == true && !value.trim().is_empty() {
                value = if html {
                    format!("<{tag}>{value}</{tag}>")
                } else {
                    format!("{md}{value}{md}")
                };
            }
        }
        let url = field(&style["link"], "url");
        if url.starts_with("https://") || url.starts_with("http://") {
            value = if html {
                format!("<a href=\"{}\">{value}</a>", escape(url))
            } else {
                format!(
                    "[{value}](<{}>)",
                    url.replace('>', "%3E").replace('<', "%3C")
                )
            }
        }
        out.push_str(&value)
    }
    out
}

struct Document {
    blocks: Map,
    images: BTreeMap<String, String>,
}
impl Document {
    fn children(&self, b: &Value, html: bool, depth: usize) -> Result<String> {
        ensure!(depth < 100, "文档层级异常");
        let mut parts = Vec::new();
        for child in array(b, "children") {
            let block = self
                .blocks
                .get(child.as_str().context("无效子块")?)
                .context("文档块不完整，请重新同步")?;
            let s = self.render(block, html, depth + 1)?;
            if !s.is_empty() {
                parts.push(s)
            }
        }
        Ok(parts.join(if html { "<br>" } else { "\n\n" }))
    }
    fn render(&self, b: &Value, html: bool, depth: usize) -> Result<String> {
        if b["table"].is_object() {
            return self.table(b, depth);
        }
        if let Some((label, _, _)) = diagram(b) {
            let key = field(b, "block_id");
            if let Some(path) = self.images.get(&format!("diagram:{key}")) {
                return Ok(if html {
                    format!("<img src=\"{path}\" alt=\"{label}\">")
                } else {
                    format!("![{label}]({path})")
                });
            }
            let parent = self
                .blocks
                .values()
                .find(|v| v["block_type"] == 1)
                .context("缺少根节点")?;
            let url = format!(
                "https://www.feishu.cn/docx/{}#{}",
                id(field(parent, "block_id"))?,
                id(key)?
            );
            return Ok(if html {
                format!("<a href=\"{url}\">{label}（在飞书查看）</a>")
            } else {
                format!("[{label}（在飞书查看）]({url})")
            });
        }
        if b["image"].is_object() {
            let img = &b["image"];
            let src = self.images.get(field(img, "token")).context("缺少图片")?;
            let width = img["width"].as_u64().unwrap_or(0).min(10000);
            let caption = field(&img["caption"], "content");
            return Ok(if html {
                format!(
                    "<img src=\"{src}\" alt=\"{}\" width=\"{width}\">",
                    escape(caption)
                )
            } else {
                format!(
                    "![{}]({src} \"feishu-width-{width}\")",
                    text(caption, false)
                )
            });
        }
        let mut content = String::new();
        for (key, val) in b.as_object().context("无效文档块")? {
            if !val["elements"].is_array() {
                continue;
            }
            content = inline(val, html);
            if !html {
                // Four spaces turn a paragraph into a Markdown code block.
                if key == "text" {
                    let elements = array(val, "elements");
                    if elements.iter().any(|e| e["equation"].is_object()) {
                        content = content.trim_start().to_string();
                        if elements
                            .iter()
                            .filter(|e| e["equation"].is_object())
                            .count()
                            == 1
                            && elements.iter().all(|e| {
                                e["equation"].is_object()
                                    || (e["text_run"].is_object()
                                        && field(&e["text_run"], "content").trim().is_empty())
                            })
                        {
                            if let Some(tex) = content
                                .trim()
                                .strip_prefix('$')
                                .and_then(|s| s.strip_suffix('$'))
                            {
                                content = format!("$$\n{tex}\n$$");
                            }
                        }
                    }
                }
                if let Some(level) = key
                    .strip_prefix("heading")
                    .and_then(|s| s.parse::<usize>().ok())
                {
                    content = format!("{} {content}", "#".repeat(level.clamp(1, 6)))
                } else {
                    content = match key.as_str() {
                        "bullet" => format!("- {content}"),
                        "ordered" => format!("1. {content}"),
                        "todo" => format!(
                            "- [{}] {content}",
                            if val["style"]["done"] == true {
                                "x"
                            } else {
                                " "
                            }
                        ),
                        "quote" => format!("> {content}"),
                        "code" => {
                            let raw: String = array(val, "elements")
                                .iter()
                                .map(|e| field(&e["text_run"], "content"))
                                .collect();
                            let mut fence = "```".to_string();
                            while raw.contains(&fence) {
                                fence.push('`')
                            }
                            format!("{fence}\n{raw}\n{fence}")
                        }
                        _ => content,
                    }
                }
            }
            break;
        }
        if b["divider"].is_object() && !html {
            content = "---".into()
        }
        let children = self.children(b, html, depth)?;
        if !children.is_empty() {
            if !content.is_empty() {
                content.push_str(if html { "<br>" } else { "\n\n" })
            }
            content.push_str(&children)
        }
        Ok(content)
    }
    fn table(&self, b: &Value, depth: usize) -> Result<String> {
        let table = &b["table"];
        let p = &table["property"];
        let cols = p["column_size"].as_u64().unwrap_or(0) as usize;
        let rows = p["row_size"].as_u64().unwrap_or(0) as usize;
        let mut cells = array(table, "cells");
        if cells.is_empty() {
            cells = array(b, "children")
        }
        ensure!(
            cols > 0 && rows > 0 && rows.checked_mul(cols) == Some(cells.len()),
            "飞书表格行列不完整"
        );
        let mut out = String::from("<table data-feishu=\"1\">\n");
        let mut covered = vec![false; cells.len()];
        for r in 0..rows {
            out.push_str("<tr>");
            for c in 0..cols {
                let i = r * cols + c;
                if covered[i] {
                    continue;
                }
                let m = &p["merge_info"][i];
                let rs = (m["row_span"].as_u64().unwrap_or(1) as usize).clamp(1, rows - r);
                let cs = (m["col_span"]
                    .as_u64()
                    .or_else(|| m["column_span"].as_u64())
                    .unwrap_or(1) as usize)
                    .clamp(1, cols - c);
                for y in r..r + rs {
                    for x in c..c + cs {
                        covered[y * cols + x] = true
                    }
                }
                let cell = self
                    .blocks
                    .get(cells[i].as_str().context("无效表格单元格")?)
                    .context("缺少表格单元格")?;
                let body = self.children(cell, true, depth + 1)?;
                let tag = if (r == 0 && p["header_row"] == true)
                    || (c == 0 && p["header_column"] == true)
                {
                    "th"
                } else {
                    "td"
                };
                let width: u64 = (c..c + cs)
                    .map(|j| p["column_width"][j].as_u64().unwrap_or(0).min(4000))
                    .sum();
                out.push_str(&format!(
                    "<{tag} rowspan=\"{rs}\" colspan=\"{cs}\" width=\"{width}\">{body}</{tag}>"
                ))
            }
            out.push_str("</tr>\n")
        }
        out.push_str("</table>");
        Ok(out)
    }
}

fn image_extension(data: &[u8]) -> Result<&'static str> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Ok("png")
    } else if data.starts_with(&[255, 216, 255]) {
        Ok("jpg")
    } else if data.starts_with(b"GIF8") {
        Ok("gif")
    } else if data.get(8..12) == Some(b"WEBP") {
        Ok("webp")
    } else if data.starts_with(b"BM") {
        Ok("bmp")
    } else {
        bail!("无法识别飞书图片，请检查素材下载权限")
    }
}

fn diagram(b: &Value) -> Option<(&'static str, &str, bool)> {
    if b["board"].is_object() || b["block_type"] == 43 {
        let token = b["board"]["token"]
            .as_str()
            .unwrap_or_else(|| field(b, "token"));
        Some(("画板", token, true))
    } else if b["mindnote"].is_object() || b["block_type"] == 29 {
        Some(("思维导图", field(&b["mindnote"], "token"), false))
    } else if b["add_ons"].is_object()
        || b["diagram"].is_object()
        || matches!(b["block_type"].as_u64(), Some(21 | 40))
    {
        Some(("嵌入图表", "", false))
    } else {
        None
    }
}

impl Feishu {
    async fn board(&self, lib: &Library<'_>, dir: &str, token: &str) -> Result<String> {
        // A board can change while keeping its token, unlike an image file.
        let url = format!(
            "{}/board/v1/whiteboards/{}/download_as_image",
            self.base,
            id(token)?
        );
        let mut res = self.http.get(url).bearer_auth(&self.token).send().await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await? {
            ensure!(bytes.len() + chunk.len() <= LIMIT, "画板超过 49 MB");
            bytes.extend_from_slice(&chunk);
        }
        if let Ok(reply) = serde_json::from_slice::<Value>(&bytes) {
            bail!(
                "飞书错误 {}，请检查画板读取权限 board:whiteboard:node:read",
                reply["code"]
            )
        }
        let path = format!("media/board-{token}.{}", image_extension(&bytes)?);
        lib.write(&format!("{dir}/{path}"), &bytes, true).await?;
        Ok(path)
    }

    async fn image(&self, lib: &Library<'_>, dir: &str, token: &str) -> Result<String> {
        id(token)?;
        let stem = format!("media/{token}");
        for ext in ["png", "jpg", "gif", "webp", "bmp"] {
            let src = format!("{stem}.{ext}");
            let path = FileStore::new(lib.root()).validate_path_public(&format!("{dir}/{src}"))?;
            if fs::symlink_metadata(path)
                .await
                .is_ok_and(|m| m.is_file() && m.len() > 0)
            {
                return Ok(src);
            }
        }
        let mut res = self
            .http
            .get(format!("{}/drive/v1/medias/{token}/download", self.base))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()
            .map_err(|e| {
                anyhow::anyhow!("图片下载失败（{:?}），请检查飞书素材读取权限", e.status())
            })?;
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await? {
            ensure!(bytes.len() + chunk.len() <= LIMIT, "图片超过 49 MB");
            bytes.extend_from_slice(&chunk)
        }
        let path = format!("{stem}.{}", image_extension(&bytes)?);
        lib.write(&format!("{dir}/{path}"), &bytes, false).await?;
        Ok(path)
    }
    pub(super) async fn markdown(
        &self,
        lib: &Library<'_>,
        dir: &str,
        token: &str,
        title: &str,
        warnings: &mut Vec<String>,
        counts: &mut BTreeMap<String, usize>,
    ) -> Result<Vec<u8>> {
        Ok(self
            .document(lib, dir, token, title, warnings, counts, "-1")
            .await?
            .output(title)?
            .into_bytes())
    }
    async fn document(
        &self,
        lib: &Library<'_>,
        dir: &str,
        token: &str,
        title: &str,
        warnings: &mut Vec<String>,
        counts: &mut BTreeMap<String, usize>,
        revision: &str,
    ) -> Result<Document> {
        let mut doc = Document {
            blocks: Map::new(),
            images: BTreeMap::new(),
        };
        let mut page = String::new();
        let mut pages = HashSet::new();
        loop {
            let mut q = vec![("page_size", "500"), ("document_revision_id", revision)];
            if !page.is_empty() {
                q.push(("page_token", &page))
            }
            let data = self
                .get(&format!("/docx/v1/documents/{}/blocks", id(token)?), &q)
                .await?;
            for item in data["items"].as_array().context("未能读取飞书内容块")? {
                let key = field(item, "block_id");
                ensure!(!key.is_empty(), "无效飞书文档块");
                doc.blocks.insert(key.to_owned(), item.clone());
            }
            if data["has_more"] != true {
                break;
            }
            page = field(&data, "page_token").to_string();
            ensure!(
                !page.is_empty() && pages.insert(page.clone()),
                "文档分页异常"
            );
        }
        let root = doc
            .blocks
            .values()
            .find(|b| b["block_type"] == 1 || b["page"].is_object())
            .context("缺少文档根节点")?;
        let mut missing = BTreeMap::new();
        for block in doc.blocks.values() {
            *counts.entry(block["block_type"].to_string()).or_default() += 1;
            if let Some((label, media, is_board)) = diagram(block) {
                let result = if is_board {
                    self.board(lib, dir, media).await
                } else {
                    Err(anyhow::anyhow!("仅提供源文档链接"))
                };
                match result {
                    Ok(path) => {
                        doc.images
                            .insert(format!("diagram:{}", field(block, "block_id")), path);
                    }
                    Err(e) => {
                        missing.insert(
                            field(block, "block_id").to_string(),
                            format!("{title} · {label}：{e}"),
                        );
                    }
                }
            }
            if block["image"].is_object() {
                let media = field(&block["image"], "token");
                if !doc.images.contains_key(media) {
                    doc.images
                        .insert(media.into(), self.image(lib, dir, media).await?);
                }
            }
        }
        if !missing.is_empty() {
            let fallback = self
                .diagrams(&doc, root, token, missing.keys().cloned().collect())
                .await;
            match fallback {
                Ok(pictures) => {
                    for (key, bytes) in pictures {
                        let path =
                            format!("media/diagram-{}.{}", id(&key)?, image_extension(&bytes)?);
                        lib.write(&format!("{dir}/{path}"), &bytes, true).await?;
                        doc.images.insert(format!("diagram:{key}"), path);
                        missing.remove(&key);
                    }
                }
                Err(e) => warnings.push(format!("{title} · 图表导出：{e}")),
            }
            warnings.extend(missing.into_values());
        }
        Ok(doc)
    }
}

impl Document {
    fn output(&self, title: &str) -> Result<String> {
        let root = self
            .blocks
            .values()
            .find(|b| b["block_type"] == 1 || b["page"].is_object())
            .context("缺少文档根节点")?;
        let body = self.children(root, false, 0)?;
        let heading = inline(&root["page"], false);
        let heading = if heading.is_empty() {
            text(title, false)
        } else {
            heading
        };
        Ok(format!("# {heading}\n\n{body}\n"))
    }

    // Only accept a patch if rendering it reproduces the exact requested Markdown.
    fn changes(&mut self, title: &str, original: &str, target: &str) -> Result<Vec<Value>> {
        ensure!(
            self.output(title)? == original,
            "飞书原文已有变化，请先同步并重新编辑"
        );
        let mut changed = BTreeMap::new();
        let mut expected = original.to_owned();
        ensure!(
            original.lines().count() == target.lines().count(),
            "新增或删除段落请在飞书中操作"
        );
        for (line, (old, new)) in original.lines().zip(target.lines()).enumerate() {
            if old == new {
                continue;
            }
            let mut lines: Vec<_> = expected.split('\n').collect();
            lines[line] = new;
            let next = lines.join("\n");
            let mut found = false;
            let mut attempts = 0;
            'blocks: for key in self.blocks.keys().cloned().collect::<Vec<_>>() {
                let block = self.blocks[&key].clone();
                for (ty, obj) in block.as_object().context("无效内容块")? {
                    for (i, el) in array(obj, "elements").iter().enumerate() {
                        let raw = field(&el["text_run"], "content");
                        if raw.is_empty() || raw.contains('\n') {
                            continue;
                        }
                        for html in [false, true] {
                            let fragment = text(raw, html);
                            for (start, _) in old.match_indices(&fragment) {
                                let end = start + fragment.len();
                                let Some(replacement) = new
                                    .strip_prefix(&old[..start])
                                    .and_then(|v| v.strip_suffix(&old[end..]))
                                else {
                                    continue;
                                };
                                attempts += 1;
                                ensure!(attempts <= 128, "无法唯一定位修改位置，请在飞书中编辑");
                                let mut plain = String::new();
                                let mut chars = replacement.chars();
                                while let Some(c) = chars.next() {
                                    if !html && c == '\\' {
                                        plain.push(chars.next().context("转义字符不完整")?)
                                    } else {
                                        plain.push(c)
                                    }
                                }
                                let plain = plain
                                    .replace("&lt;", "<")
                                    .replace("&gt;", ">")
                                    .replace("&quot;", "\"")
                                    .replace("&amp;", "&");
                                let mut candidate = block.clone();
                                candidate[ty]["elements"][i]["text_run"]["content"] = json!(plain);
                                self.blocks.insert(key.clone(), candidate);
                                if self.output(title)? == next {
                                    changed.insert(key.clone(), ty.clone());
                                    found = true;
                                    break 'blocks;
                                }
                                self.blocks.insert(key.clone(), block.clone());
                            }
                        }
                    }
                }
            }
            ensure!(
                found,
                "该修改涉及格式、结构或多个文本片段，请分次编辑或在飞书中修改"
            );
            expected = next;
            ensure!(changed.len() <= 50, "请分批修改文档");
        }
        ensure!(expected == target, "请保留原文换行和格式");
        Ok(changed.into_iter().map(|(key,ty)|json!({"block_id":key,"update_text_elements":{"elements":self.blocks[&key][&ty]["elements"]}})).collect())
    }
}
impl Feishu {
    pub(super) async fn patch_text(
        &self,
        lib: &Library<'_>,
        dir: &str,
        token: &str,
        title: &str,
        before: &[u8],
        content: &str,
    ) -> Result<()> {
        let path = format!("/docx/v1/documents/{}", id(token)?);
        let info = self.get(&path, &[]).await?;
        let rev = info["document"]["revision_id"]
            .as_i64()
            .filter(|v| *v > 0)
            .context("无法确认飞书版本")?
            .to_string();
        let mut doc = self
            .document(
                lib,
                dir,
                token,
                title,
                &mut vec![],
                &mut BTreeMap::new(),
                &rev,
            )
            .await?;
        let original = std::str::from_utf8(before)?;
        let request = if let Some(extra) = content
            .strip_prefix(original)
            .and_then(|s| s.strip_prefix('\n'))
            .and_then(|s| s.strip_suffix('\n'))
        {
            ensure!(
                doc.output(title)? == original,
                "飞书原文已有变化，请先同步并重新编辑"
            );
            let root = doc
                .blocks
                .values()
                .find(|b| b["block_type"] == 1)
                .context("缺少文档根节点")?;
            let parent = id(field(root, "block_id"))?;
            let mut children = vec![];
            for paragraph in extra.split("\n\n") {
                ensure!(
                    !paragraph.trim().is_empty() && text(paragraph, false) == paragraph,
                    "追加内容仅支持纯文本段落，请用空行分隔"
                );
                children.push(json!({"block_type":2,"text":{"elements":[{"text_run":{"content":paragraph}}]}}));
                ensure!(children.len() <= 50, "请分批追加段落");
            }
            self.http
                .post(format!("{}{path}/blocks/{parent}/children", self.base))
                .json(&json!({"index":-1,"children":children}))
        } else {
            let requests = doc.changes(title, original, content)?;
            if requests.is_empty() {
                return Ok(());
            }
            self.http
                .patch(format!("{}{path}/blocks/batch_update", self.base))
                .json(&json!({"requests":requests}))
        };
        let response = request
            .bearer_auth(&self.token)
            .query(&[("document_revision_id", &rev)])
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("飞书连接异常，请同步核对结果"))?;
        ensure!(
            response.status().is_success(),
            "飞书拒绝保存（{}），请检查编辑权限并同步最新版本",
            response.status()
        );
        let reply: Value = response.json().await?;
        ensure!(
            reply["code"] == 0,
            "飞书保存失败 {}：{}，请检查权限或同步最新版本",
            reply["code"],
            reply["msg"]
        );
        Ok(())
    }
}
