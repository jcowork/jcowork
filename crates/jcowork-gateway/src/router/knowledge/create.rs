//! Resolve the destination from the owner's saved source, never from model or UI input.
use super::*;

pub(super) fn validate(title: &str, content: &str) -> Result<()> {
    ensure!(
        !title.trim().is_empty() && title.chars().count() <= 200,
        "请输入 1 至 200 字的标题"
    );
    ensure!(
        content.chars().count() <= 2000,
        "新建文档正文最多 2000 字，可在创建后继续编辑"
    );
    Ok(())
}

impl Feishu {
    async fn post_data(&self, path: &str, body: Value) -> Result<Value> {
        let reply: Value = self
            .http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            reply["code"] == 0,
            "飞书 {}：{}，请检查目标位置的写入权限",
            reply["code"],
            reply["msg"]
        );
        Ok(reply["data"].clone())
    }

    pub(super) async fn create_document(
        &self,
        source: &Source,
        title: &str,
        content: &str,
    ) -> Result<Value> {
        validate(title, content)?;
        let mut body = json!({"node_type":"origin","obj_type":"docx","title":title.trim()});
        let space = match source.kind.as_str() {
            "space" => id(&source.token)?.to_owned(),
            "resolve" | "wiki" | "docx" | "docs" => {
                let node = self.node(source).await.context(
                    "无法定位原飞书节点，请检查权限。独立云文档需先移入飞书知识库才能创建子文档",
                )?;
                if source.kind != "resolve" {
                    body["parent_node_token"] = json!(id(field(&node, "node_token"))?);
                }
                id(field(&node, "space_id"))?.to_owned()
            }
            _ => bail!("未绑定飞书知识库或文档"),
        };
        let data = self
            .post_data(&format!("/wiki/v2/spaces/{space}/nodes"), body)
            .await?;
        // Once created, report partial success so a retry cannot duplicate the node.
        let node = &data["node"];
        let key = id(field(node, "node_token"))
            .context("飞书已返回创建成功，请到原位置核实，避免重复创建")?;
        let mut result =
            json!({"url":format!("https://www.feishu.cn/wiki/{key}"),"paused":source.paused});
        if !content.is_empty() {
            let write: Result<()> = async {
                let doc = id(field(node,"obj_token"))?;
                self.post_data(&format!("/docx/v1/documents/{doc}/blocks/{doc}/children"),
                    json!({"index":-1,"children":[{"block_type":2,"text":{"elements":[{"text_run":{"content":content}}]}}]})).await?;
                Ok(())
            }.await;
            if let Err(e) = write {
                result["warning"] = json!(format!("文档已创建，正文写入未确认，请打开核对：{e}"));
            }
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        routing::{get, post},
    };

    #[tokio::test]
    async fn destinations() -> Result<()> {
        let app = Router::new()
            .route(
                "/wiki/v2/spaces/get_node",
                get(|Query(q): Query<BTreeMap<String, String>>| async move {
                    if q["token"] == "standalone" {
                        return Json(json!({"code":1}));
                    }
                    Json(json!({"code":0,"data":{"node":{"space_id":"42","node_token":"parent"}}}))
                }),
            )
            .route(
                "/wiki/v2/spaces/42/nodes",
                post(|Json(b): Json<Value>| async move {
                    assert_eq!(b["obj_type"], "docx");
                    assert_eq!(b["node_type"], "origin");
                    if b["title"] == "root" {
                        assert!(b.get("parent_node_token").is_none());
                    } else {
                        assert_eq!(b["parent_node_token"], "parent");
                    }
                    Json(json!({"code":0,"data":{"node":{"node_token":"new","obj_token":"doc"}}}))
                }),
            )
            .route(
                "/docx/v1/documents/doc/blocks/doc/children",
                post(|Json(body): Json<Value>| async move {
                    if body["children"][0]["text"]["elements"][0]["text_run"]["content"]
                        == "success"
                    {
                        Json(json!({"code":0,"data":{}}))
                    } else {
                        Json(json!({"code":999,"msg":"denied"}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let api = Feishu {
            base: format!("http://{}", listener.local_addr()?),
            http: reqwest::Client::builder().no_proxy().build()?,
            token: "test".into(),
        };
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for (url, space) in [
            ("42", true),
            ("https://a.feishu.cn/wiki/abc", true),
            ("https://a.feishu.cn/wiki/abc", false),
            ("https://a.feishu.cn/docx/abc", false),
            ("https://a.feishu.cn/docs/abc", false),
        ] {
            let source = parse(url, space)?;
            let result = api
                .create_document(&source, if space { "root" } else { "child" }, "")
                .await?;
            assert_eq!(result["url"], "https://www.feishu.cn/wiki/new");
        }
        let standalone = parse("https://a.feishu.cn/docx/standalone", false)?;
        assert!(api.create_document(&standalone, "child", "").await.is_err());
        let partial = api
            .create_document(&parse("42", true)?, "root", "text")
            .await?;
        assert!(partial["warning"].is_string());
        let written = api
            .create_document(&parse("42", true)?, "root", "success")
            .await?;
        assert!(written.get("warning").is_none());
        server.abort();
        Ok(())
    }
}
