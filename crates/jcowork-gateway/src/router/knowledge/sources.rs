use super::*;

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Binding {
    pub kind: String,
    pub token: String,
}

impl Source {
    pub(super) fn roots(&self) -> impl Iterator<Item = (&str, &str)> {
        std::iter::once((self.kind.as_str(), self.token.as_str())).chain(
            self.additional
                .iter()
                .map(|b| (b.kind.as_str(), b.token.as_str())),
        )
    }

    fn contains_document(&self, token: &str) -> bool {
        !token.is_empty()
            && (self.files.contains_key(token)
                || self.objects.contains(token)
                || self
                    .roots()
                    .any(|(kind, key)| kind != "space" && kind != "resolve" && key == token))
    }
}

impl Feishu {
    // Check the live parent chain as well as saved IDs: the child may have
    // been created since the last sync, or its previous import may have failed.
    async fn check_ancestors(&self, existing: &Source, mut node: Value) -> Result<()> {
        let mut visited = HashSet::new();
        loop {
            let key = id(field(&node, "node_token"))?;
            let space = id(field(&node, "space_id"))?;
            ensure!(
                visited.insert(key.to_owned()),
                "飞书节点层级异常，无法确认是否重复"
            );
            ensure!(
                !existing
                    .roots()
                    .any(|(kind, token)| kind == "space" && token == space),
                "该文档已包含在已添加的飞书知识库中"
            );
            let covered = existing.contains_document(key)
                || existing.contains_document(field(&node, "obj_token"));
            if visited.len() == 1 {
                ensure!(!covered, "该飞书文档已添加或已作为子文档导入");
            } else {
                ensure!(!covered, "该文档是已添加飞书文档的子文档，无需重复添加");
            }
            let parent = field(&node, "parent_node_token");
            if parent.is_empty() {
                return Ok(());
            }
            ensure!(
                !existing.contains_document(parent),
                "该文档是已添加飞书文档的子文档，无需重复添加"
            );
            node = self
                .lookup("wiki", id(parent)?)
                .await
                .context("无法核对飞书父节点，请检查访问权限后重试")?;
        }
    }

    pub(super) async fn resolve_space(&self, s: &mut Source) -> Result<()> {
        if s.kind == "resolve" {
            s.token = id(field(&self.node(s).await?, "space_id"))?.to_owned();
            s.kind = "space".into();
        }
        Ok(())
    }

    pub(super) async fn check_source(
        &self,
        existing: Option<&Source>,
        source: &mut Source,
        name: &str,
    ) -> Result<()> {
        self.resolve_space(source).await?;
        if source.kind == "space" {
            ensure!(
                !existing
                    .is_some_and(|s| s.roots().any(|(k, t)| k == "space" && t == source.token)),
                "该飞书知识库已添加"
            );
            self.get(
                &format!("/wiki/v2/spaces/{}/nodes", source.token),
                &[("page_size", "1")],
            )
            .await?;
            return Ok(());
        }
        if let Some(s) = existing {
            ensure!(
                !s.contains_document(&source.token),
                "该飞书文档已添加或已作为子文档导入"
            );
            match self.node(source).await {
                Ok(node) => return self.check_ancestors(s, node).await,
                Err(e)
                    if source.kind != "wiki"
                        && e.to_string()
                            .to_lowercase()
                            .contains("document is not in wiki") =>
                {
                    ()
                }
                Err(e) => return Err(e.context("无法核对飞书文档层级，请检查链接和访问权限后重试")),
            }
        }
        match source.kind.as_str() {
            "wiki" => {
                self.node(source).await?;
            }
            "docx" => {
                self.get(
                    &format!("/docx/v1/documents/{}/blocks", source.token),
                    &[("page_size", "1")],
                )
                .await?;
            }
            _ => {
                self.content(&json!({"obj_type":"doc","obj_token":source.token}), name)
                    .await?;
            }
        }
        Ok(())
    }

    pub(super) async fn root_node(&self, kind: &str, token: &str, name: &str) -> Result<Value> {
        if kind == "space" {
            return Ok(json!({"space_id":token,"has_child":true,"obj_type":"folder"}));
        }
        match self.lookup(kind, token).await {
            Ok(node) => Ok(node),
            Err(_) if matches!(kind, "docx" | "docs") => {
                let ty = if kind == "docx" { "docx" } else { "doc" };
                Ok(json!({"node_token":token,"obj_token":token,"obj_type":ty,"title":name}))
            }
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};

    #[tokio::test]
    async fn reject_duplicate_sources_and_descendants_before_sync() -> Result<()> {
        let app = Router::new().route("/wiki/v2/spaces/get_node",get(|Query(q):Query<BTreeMap<String,String>>|async move {
            let token = q["token"].as_str();
            let (key, parent, obj) = match token {
                "root" | "docRoot" => ("root","","docRoot"),
                "mid" => ("mid","root","docMid"),
                "leaf" | "docLeaf" => ("leaf","mid","docLeaf"),
                "sibling" => ("sibling","","docOther"),
                "standalone" => return Json(json!({"code":131005,"msg":"document is not in wiki"})),
                _ => return Json(json!({"code":1,"msg":"permission denied"})),
            };
            Json(json!({"code":0,"data":{"node":{"node_token":key,"space_id":"42","obj_token":obj,"parent_node_token":parent}}}))
        })).route("/docx/v1/documents/standalone/blocks",get(||async {Json(json!({"code":0,"data":{}}))}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let api = Feishu {
            base: format!("http://{}", listener.local_addr()?),
            http: reqwest::Client::builder().no_proxy().build()?,
            token: "test".into(),
        };
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut base = parse("https://a.feishu.cn/wiki/root", false)?;
        for path in [
            "wiki/root?from=share",
            "docx/docRoot",
            "wiki/mid",
            "wiki/leaf",
            "docx/docLeaf",
            "docx/unknown",
        ] {
            let mut candidate = parse(&format!("https://b.feishu.cn/{path}"), false)?;
            assert!(
                api.check_source(Some(&base), &mut candidate, "test")
                    .await
                    .is_err(),
                "{path}"
            );
        }
        for path in ["wiki/sibling", "docx/standalone"] {
            let mut other = parse(&format!("https://b.feishu.cn/{path}"), false)?;
            api.check_source(Some(&base), &mut other, "test").await?;
        }
        base.additional.push(Binding {
            kind: "space".into(),
            token: "42".into(),
        });
        let restored: Source = serde_json::from_value(serde_json::to_value(&base)?)?;
        assert_eq!(restored.token, "root");
        for space in [true, false] {
            let mut other = parse("https://a.feishu.cn/wiki/sibling", space)?;
            assert!(
                api.check_source(Some(&restored), &mut other, "test")
                    .await
                    .is_err()
            );
        }
        server.abort();
        Ok(())
    }
}
