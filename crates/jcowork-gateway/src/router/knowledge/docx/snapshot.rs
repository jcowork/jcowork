//! Some older Feishu diagrams are opaque blocks. Use an image from the
//! official Word export only when all visual blocks can be matched in order.
use super::*;
use quick_xml::{events::Event, Reader};
use std::io::{Cursor, Read};
use zip::ZipArchive;

fn visuals<'a>(
    doc: &'a Document,
    node: &'a Value,
    order: &mut Vec<&'a str>,
    depth: usize,
) -> Result<()> {
    ensure!(depth < 100, "文档层级异常");
    if diagram(node).is_some() || node["image"].is_object() {
        order.push(field(node, "block_id"));
    }
    let cells = array(&node["table"], "cells");
    let children = if cells.is_empty() {
        array(node, "children")
    } else {
        cells
    };
    for child in children {
        let b = doc
            .blocks
            .get(child.as_str().context("无效块")?)
            .context("缺少文档块")?;
        visuals(doc, b, order, depth + 1)?;
    }
    Ok(())
}

fn part(archive: &mut ZipArchive<Cursor<Vec<u8>>>, name: &str) -> Result<Vec<u8>> {
    let file = archive.by_name(name)?;
    ensure!(file.size() <= LIMIT as u64, "导出内容过大");
    let mut data = Vec::new();
    file.take((LIMIT + 1) as u64).read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT, "导出内容过大");
    Ok(data)
}
fn refs(xml: &[u8], rels: bool) -> Result<Vec<(String, String)>> {
    let mut reader = Reader::from_reader(xml);
    let mut result = vec![];
    loop {
        match reader.read_event()? {
            Event::Start(e) | Event::Empty(e) => {
                let (first, second) = match (rels, e.local_name().as_ref()) {
                    (true, b"Relationship") => ("Id", "Target"),
                    (false, b"blip") => ("r:embed", ""),
                    (false, b"imagedata") => ("r:id", ""),
                    _ => continue,
                };
                let attr = |key: &str| -> Result<String> {
                    let Some(a) = e.try_get_attribute(key)? else {
                        return Ok(String::new());
                    };
                    Ok(String::from_utf8(a.value.into_owned())?)
                };
                let key = attr(first)?;
                if !key.is_empty() {
                    result.push((key, if rels { attr(second)? } else { String::new() }))
                }
            }
            Event::Eof => break,
            _ => (),
        }
    }
    Ok(result)
}

fn extract(
    data: Vec<u8>,
    order: Vec<String>,
    wanted: HashSet<String>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut zip = ZipArchive::new(Cursor::new(data))?;
    let rels: BTreeMap<_, _> = refs(&part(&mut zip, "word/_rels/document.xml.rels")?, true)?
        .into_iter()
        .collect();
    let images = refs(&part(&mut zip, "word/document.xml")?, false)?;
    ensure!(
        images.len() == order.len(),
        "Word 图片与文档块数量不同，无法确认位置"
    );
    let mut out = BTreeMap::new();
    let mut total = 0;
    for (key, (rid, _)) in order.into_iter().zip(images) {
        if !wanted.contains(&key) {
            continue;
        }
        let target = rels.get(&rid).context("缺少图片引用")?;
        let target = target.strip_prefix("/word/").unwrap_or(target);
        ensure!(
            target.starts_with("media/") && !target.contains(".."),
            "无效图片引用"
        );
        let bytes = part(&mut zip, &format!("word/{target}"))?;
        total += bytes.len();
        ensure!(total <= LIMIT, "图表总大小超过限制");
        image_extension(&bytes)?;
        out.insert(key, bytes);
    }
    Ok(out)
}

impl Feishu {
    async fn export_word(&self, token: &str) -> Result<Vec<u8>> {
        let base = format!("{}/drive/v1/export_tasks", self.base);
        let reply: Value = self
            .http
            .post(&base)
            .bearer_auth(&self.token)
            .json(&json!({"type":"docx","file_extension":"docx","token":token}))
            .send()
            .await?
            .json()
            .await?;
        ensure!(
            reply["code"] == 0,
            "飞书 Word 导出失败 {}，请检查导出权限",
            reply["code"]
        );
        let ticket = id(field(&reply["data"], "ticket"))?;
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let data = self
                .get(
                    &format!("/drive/v1/export_tasks/{ticket}"),
                    &[("token", token)],
                )
                .await?;
            let result = &data["result"];
            match result["job_status"].as_u64() {
                Some(1 | 2) => continue,
                Some(0) => (),
                _ => bail!("飞书 Word 导出状态异常 {}", result["job_status"]),
            }
            let file = id(field(result, "file_token"))?;
            let mut res = self
                .http
                .get(format!("{base}/file/{file}/download"))
                .bearer_auth(&self.token)
                .send()
                .await?
                .error_for_status()?;
            let mut bytes = vec![];
            while let Some(chunk) = res.chunk().await? {
                ensure!(bytes.len() + chunk.len() <= LIMIT, "Word 文件过大");
                bytes.extend_from_slice(&chunk);
            }
            return Ok(bytes);
        }
        bail!("飞书 Word 导出超时")
    }

    pub(super) async fn diagrams(
        &self,
        doc: &Document,
        root: &Value,
        token: &str,
        wanted: HashSet<String>,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let mut order = vec![];
        visuals(doc, root, &mut order, 0)?;
        let order = order.into_iter().map(str::to_owned).collect();
        let data = self.export_word(token).await?;
        tokio::task::spawn_blocking(move || extract(data, order, wanted)).await?
    }
}
#[test]
fn word_order() -> Result<()> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("word/document.xml", opts)?;
    zip.write_all(br#"<w:document><a:blip r:embed="a"/><a:blip r:embed="b"/></w:document>"#)?;
    zip.start_file("word/_rels/document.xml.rels", opts)?;
    zip.write_all(
        br#"<Relationships><Relationship Id="b" Target="media/chart.png"/></Relationships>"#,
    )?;
    zip.start_file("word/media/chart.png", opts)?;
    zip.write_all(b"GIF89a")?;
    let data = zip.finish()?.into_inner();
    let wanted = HashSet::from(["mind".into()]);
    assert!(extract(data.clone(), vec!["mind".into()], wanted.clone()).is_err());
    let out = extract(data, vec!["photo".into(), "mind".into()], wanted)?;
    assert_eq!(out["mind"], b"GIF89a");
    Ok(())
}
