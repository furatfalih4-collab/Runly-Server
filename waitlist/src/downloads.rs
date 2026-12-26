//! Public installer metadata. No session, credentials or provider calls.
use super::{json, Json, Shared, State, Value};
use reqwest::Url;

#[derive(Default)]
pub(super) struct Catalog {
    desktop: Vec<Value>,
    local: Vec<Value>,
}

impl Catalog {
    pub(super) fn parse(raw: &str) -> Option<Self> {
        if raw.len() > 256 * 1024 {
            return None;
        }
        let mut list = Self::default();
        for row in serde_json::from_str::<Vec<Value>>(raw).ok()? {
            let field = |name: &str| row.get(name)?.as_str().filter(|s| !s.trim().is_empty());
            let sha = field("sha256")?;
            let url = Url::parse(field("url")?).ok()?;
            if sha.len() != 64
                || !sha.bytes().all(|c| c.is_ascii_hexdigit())
                || url.scheme() != "https"
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
            // Only publish explicitly allowed fields.
            let mut release = json!({
                "version": field("version")?, "platform": field("platform")?,
                "architecture": field("architecture")?, "url": url.as_str(), "sha256":sha
            });
            match row.get("edition") {
                None => list.desktop.push(release),
                Some(edition) => {
                    release["edition"] = edition.clone();
                    match edition.as_str()? {
                        "local" => list.local.push(release),
                        "desktop" => list.desktop.push(release),
                        _ => return None,
                    }
                }
            }
        }
        Some(list)
    }
}

pub(super) async fn desktop(State(app): State<Shared>) -> Json<Value> {
    Json(json!({"releases":app.downloads.desktop}))
}
pub(super) async fn local(State(app): State<Shared>) -> Json<Value> {
    Json(json!({"releases":app.downloads.local}))
}

#[test]
fn checks_metadata_and_editions() {
    let row = json!({"version":"0.1.1","platform":"windows","architecture":"x64",
        "url":"https://example.org/RunlySetup.exe","sha256":"a".repeat(64),"extra":true});
    let mut local = row.clone();
    local["edition"] = json!("local");
    let list = Catalog::parse(&json!([row, local]).to_string()).unwrap();
    assert_eq!(list.desktop.len(), 1);
    assert!(list.desktop[0].get("extra").is_none());
    assert_eq!(list.local.len(), 1);
    assert_eq!(list.local[0]["edition"], "local");
    for (key, value) in [
        ("sha256", "123"),
        ("url", "http://example.org"),
        ("edition", "typo"),
    ] {
        let mut broken = row.clone();
        broken[key] = json!(value);
        assert!(Catalog::parse(&json!([broken]).to_string()).is_none());
    }
}
