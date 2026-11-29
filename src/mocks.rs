//! JEE Main mock-test scores, read from the mock site's Firestore with a
//! read-only Google service account (see README: "Mock-test leaderboard").
//!
//! Firestore layout (written by the mock site):
//!   tests/{testId}            opens, closes (timestamps), minutes
//!   keys/{testId}             json: {"questions": [{id, subject, type, correct | answer}]}
//!   attempts/{testId}__{uid}  uid, testId, name, answers (JSON string), submitted, startedAt, submittedAt
//!
//! Marking matches the site's scoring.js: +4 right, -1 wrong, 0 blank.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context as _};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

const SCOPE: &str = "https://www.googleapis.com/auth/datastore";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

// ---------- data ----------

#[derive(Debug, Clone)]
pub struct Test {
    pub id: String,
    pub opens: Option<DateTime<Utc>>,
    pub closes: Option<DateTime<Utc>>,
    pub minutes: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Question {
    pub id: String,
    pub subject: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub correct: Option<i64>,
    #[serde(default)]
    pub answer: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Key {
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone)]
pub struct Attempt {
    pub name: String,
    pub answers: HashMap<String, Value>,
    pub submitted: bool,
    pub started_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scored {
    pub rank: usize,
    pub name: String,
    pub physics: i64,
    pub chemistry: i64,
    pub maths: i64,
    pub total: i64,
}

// ---------- scoring (port of the site's scoring.js) ----------

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Correct,
    Incorrect,
    Blank,
}

fn outcome(q: &Question, a: Option<&Value>) -> Outcome {
    let Some(a) = a else { return Outcome::Blank };
    let choice = a.get("choice").and_then(|c| c.as_i64().or_else(|| c.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)));
    let value = match a.get("value") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    if choice.is_none() && value.is_empty() {
        return Outcome::Blank;
    }
    let right = if q.kind == "mcq" {
        choice.is_some() && choice == q.correct
    } else {
        match (value.parse::<f64>(), q.answer) {
            (Ok(v), Some(ans)) => v.is_finite() && (v - ans).abs() < 1e-9,
            _ => false,
        }
    };
    if right {
        Outcome::Correct
    } else {
        Outcome::Incorrect
    }
}

/// Marks per subject as (physics, chemistry, maths).
pub fn score(key: &Key, answers: &HashMap<String, Value>) -> (i64, i64, i64) {
    let (mut p, mut c, mut m) = (0, 0, 0);
    for q in &key.questions {
        let marks = match outcome(q, answers.get(&q.id)) {
            Outcome::Correct => 4,
            Outcome::Incorrect => -1,
            Outcome::Blank => 0,
        };
        match q.subject.as_str() {
            "physics" => p += marks,
            "chemistry" => c += marks,
            "maths" => m += marks,
            _ => {}
        }
    }
    (p, c, m)
}

pub fn max_marks(key: &Key) -> i64 {
    key.questions.len() as i64 * 4
}

/// An attempt counts once it is submitted, or once its time is up (a student
/// who closed the tab never submits). Attempts still in progress are left out.
pub fn is_final(a: &Attempt, test: &Test, now: DateTime<Utc>) -> bool {
    if a.submitted {
        return true;
    }
    let by_timer = match (a.started_at, test.minutes) {
        (Some(t0), Some(min)) => Some(t0 + chrono::Duration::minutes(min)),
        _ => None,
    };
    let end = match (by_timer, test.closes) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    end.is_some_and(|end| now >= end)
}

/// Sort by total, then maths, then physics (the site's admin table order).
/// Equal totals share a rank, as on the site and the scores sheet.
pub fn rank(key: &Key, test: &Test, attempts: &[Attempt], now: DateTime<Utc>) -> Vec<Scored> {
    let mut rows: Vec<Scored> = attempts
        .iter()
        .filter(|a| is_final(a, test, now))
        .map(|a| {
            let (physics, chemistry, maths) = score(key, &a.answers);
            Scored { rank: 0, name: a.name.clone(), physics, chemistry, maths, total: physics + chemistry + maths }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.total.cmp(&a.total).then(b.maths.cmp(&a.maths)).then(b.physics.cmp(&a.physics)).then(a.name.cmp(&b.name))
    });
    for i in 0..rows.len() {
        rows[i].rank = if i > 0 && rows[i].total == rows[i - 1].total { rows[i - 1].rank } else { i + 1 };
    }
    rows
}

/// `+lb mocks` -> the latest test that has opened; `+lb mocks 2` / `test2` -> test2;
/// `+lb mocks sample` / `0` -> test0.
pub fn pick_test<'a>(tests: &'a [Test], arg: Option<&str>, now: DateTime<Utc>) -> Option<&'a Test> {
    match arg.map(str::to_lowercase) {
        Some(a) => {
            let id = match a.as_str() {
                "sample" => "test0".to_string(),
                _ if a.starts_with("test") => a,
                _ => format!("test{a}"),
            };
            tests.iter().find(|t| t.id == id)
        }
        None => tests.iter().filter(|t| t.opens.is_some_and(|o| o <= now)).max_by_key(|t| t.opens),
    }
}

pub fn test_title(id: &str) -> String {
    match id.strip_prefix("test") {
        Some("0") => "Sample Mock Test".into(),
        Some(n) => format!("Mock Test {n}"),
        None => id.to_string(),
    }
}

/// The leaderboard card for one test (top 10).
pub fn card(test: &Test, key: &Key, ranked: &[Scored]) -> (crate::render::lb::Board, Vec<crate::render::lb::LbRow>) {
    use crate::render::lb::{Board, LbRow};
    let ist = chrono::FixedOffset::east_opt(5 * 3600 + 1800).expect("IST offset");
    let date = test.opens.map(|o| o.with_timezone(&ist).format("%d %b %Y").to_string()).unwrap_or_default();
    let cmd = match test.id.strip_prefix("test") {
        Some("0") => "+lb mocks sample".to_string(),
        Some(n) => format!("+lb mocks {n}"),
        None => format!("+lb mocks {}", test.id),
    };
    let board = Board {
        kicker: "JEE MAIN MOCKS".into(),
        title: test_title(&test.id),
        date,
        val_label: format!("SCORE / {}", max_marks(key)),
        footer_left: format!("{} scored attempt{}", ranked.len(), if ranked.len() == 1 { "" } else { "s" }),
        footer_right: cmd,
    };
    let rows = ranked
        .iter()
        .take(10)
        .map(|r| LbRow {
            rank: r.rank,
            username: r.name.clone(),
            value: r.total,
            detail: Some(format!("P {}  ·  C {}  ·  M {}", r.physics, r.chemistry, r.maths)),
        })
        .collect();
    (board, rows)
}

// ---------- Firestore REST decoding ----------

fn field<'a>(doc: &'a Value, name: &str) -> Option<&'a Value> {
    doc.get("fields")?.get(name)
}

fn f_str(doc: &Value, name: &str) -> Option<String> {
    field(doc, name)?.get("stringValue")?.as_str().map(str::to_string)
}

fn f_bool(doc: &Value, name: &str) -> bool {
    field(doc, name).and_then(|v| v.get("booleanValue")).and_then(Value::as_bool).unwrap_or(false)
}

fn f_int(doc: &Value, name: &str) -> Option<i64> {
    let v = field(doc, name)?;
    // integerValue arrives as a string in the REST API
    v.get("integerValue")
        .and_then(|i| i.as_str().and_then(|s| s.parse().ok()).or_else(|| i.as_i64()))
        .or_else(|| v.get("doubleValue").and_then(Value::as_f64).map(|d| d as i64))
}

fn f_time(doc: &Value, name: &str) -> Option<DateTime<Utc>> {
    let s = field(doc, name)?.get("timestampValue")?.as_str()?;
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Utc))
}

fn doc_id(doc: &Value) -> String {
    doc.get("name").and_then(Value::as_str).and_then(|n| n.rsplit('/').next()).unwrap_or_default().to_string()
}

pub fn parse_tests(list: &Value) -> Vec<Test> {
    list.get("documents")
        .and_then(Value::as_array)
        .map(|docs| {
            docs.iter()
                .map(|d| Test {
                    id: doc_id(d),
                    opens: f_time(d, "opens"),
                    closes: f_time(d, "closes"),
                    minutes: f_int(d, "minutes"),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn parse_key(doc: &Value) -> anyhow::Result<Key> {
    let text = f_str(doc, "json").ok_or_else(|| anyhow!("key doc has no json field"))?;
    serde_json::from_str(&text).context("parsing key json")
}

/// The body of a runQuery response: one element per document (plus a trailing
/// readTime-only element).
pub fn parse_attempts(res: &Value) -> Vec<Attempt> {
    res.as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|x| x.get("document"))
                .map(|d| Attempt {
                    name: f_str(d, "name").unwrap_or_else(|| "(no name)".into()),
                    answers: f_str(d, "answers").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
                    submitted: f_bool(d, "submitted"),
                    started_at: f_time(d, "startedAt"),
                })
                .collect()
        })
        .unwrap_or_default()
}

// ---------- client ----------

#[derive(Deserialize)]
struct ServiceAccount {
    client_email: String,
    private_key: String,
    #[serde(default)]
    token_uri: Option<String>,
}

pub struct Firestore {
    http: reqwest::Client,
    sa: ServiceAccount,
    base: String,
    token: Mutex<Option<(String, Instant)>>,
}

impl Firestore {
    /// Reads the key from `FIRESTORE_SA_JSON` (the service-account JSON, raw or
    /// base64). Returns None when unset, so the bot still runs without it.
    pub fn from_env(http: reqwest::Client, project_id: &str) -> anyhow::Result<Option<Self>> {
        let Ok(raw) = std::env::var("FIRESTORE_SA_JSON") else { return Ok(None) };
        let raw = raw.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        let text = if raw.starts_with('{') {
            raw.to_string()
        } else {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw)
                .context("FIRESTORE_SA_JSON is neither JSON nor base64")?;
            String::from_utf8(bytes).context("FIRESTORE_SA_JSON base64 is not utf-8")?
        };
        let sa: ServiceAccount = serde_json::from_str(&text).context("FIRESTORE_SA_JSON is not a service-account key")?;
        // fail at startup, not on first use, if the key is malformed
        jsonwebtoken::EncodingKey::from_rsa_pem(sa.private_key.as_bytes()).context("FIRESTORE_SA_JSON private_key")?;
        let base = format!("https://firestore.googleapis.com/v1/projects/{project_id}/databases/(default)/documents");
        Ok(Some(Self { http, sa, base, token: Mutex::new(None) }))
    }

    async fn access_token(&self) -> anyhow::Result<String> {
        let mut slot = self.token.lock().await;
        if let Some((tok, until)) = slot.as_ref() {
            if Instant::now() < *until {
                return Ok(tok.clone());
            }
        }
        let now = Utc::now().timestamp();
        let token_uri = self.sa.token_uri.as_deref().unwrap_or(DEFAULT_TOKEN_URI);
        let claims = json!({
            "iss": self.sa.client_email, "scope": SCOPE, "aud": token_uri, "iat": now, "exp": now + 3600,
        });
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(self.sa.private_key.as_bytes())?;
        let assertion = jsonwebtoken::encode(&jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256), &claims, &key)?;
        let res = self
            .http
            .post(token_uri)
            .form(&[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"), ("assertion", &assertion)])
            .send()
            .await?;
        if !res.status().is_success() {
            bail!("token exchange {}: {}", res.status(), res.text().await.unwrap_or_default());
        }
        #[derive(Deserialize)]
        struct Tok {
            access_token: String,
            expires_in: u64,
        }
        let t: Tok = res.json().await?;
        let until = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(120));
        *slot = Some((t.access_token.clone(), until));
        Ok(t.access_token)
    }

    async fn call(&self, req: reqwest::RequestBuilder) -> anyhow::Result<Value> {
        let res = req.bearer_auth(self.access_token().await?).send().await?;
        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            bail!("firestore {status}: {}", body.chars().take(200).collect::<String>());
        }
        Ok(res.json().await?)
    }

    pub async fn tests(&self) -> anyhow::Result<Vec<Test>> {
        let v = self.call(self.http.get(format!("{}/tests?pageSize=100", self.base))).await?;
        Ok(parse_tests(&v))
    }

    pub async fn key(&self, test_id: &str) -> anyhow::Result<Key> {
        let v = self.call(self.http.get(format!("{}/keys/{test_id}", self.base))).await?;
        parse_key(&v)
    }

    pub async fn attempts(&self, test_id: &str) -> anyhow::Result<Vec<Attempt>> {
        let body = json!({"structuredQuery": {
            "from": [{"collectionId": "attempts"}],
            "where": {"fieldFilter": {"field": {"fieldPath": "testId"}, "op": "EQUAL", "value": {"stringValue": test_id}}},
        }});
        let v = self.call(self.http.post(format!("{}:runQuery", self.base)).json(&body)).await?;
        Ok(parse_attempts(&v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TESTS: &str = include_str!("../tests/fixtures/mocks/tests.json");
    const KEY: &str = include_str!("../tests/fixtures/mocks/key_test1.json");
    const ATTEMPTS: &str = include_str!("../tests/fixtures/mocks/attempts_test1.json");

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-05T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    fn fixture() -> (Vec<Test>, Key, Vec<Attempt>) {
        let tests = parse_tests(&serde_json::from_str(TESTS).unwrap());
        let key = parse_key(&serde_json::from_str(KEY).unwrap()).unwrap();
        let attempts = parse_attempts(&serde_json::from_str(ATTEMPTS).unwrap());
        (tests, key, attempts)
    }

    #[test]
    fn parses_fixture_documents() {
        let (tests, key, attempts) = fixture();
        assert_eq!(tests.len(), 3);
        assert_eq!(tests.iter().find(|t| t.id == "test1").unwrap().minutes, Some(180));
        assert_eq!(key.questions.len(), 6);
        assert_eq!(max_marks(&key), 24);
        assert_eq!(attempts.len(), 6);
    }

    #[test]
    fn scores_and_ranks_like_the_site() {
        let (tests, key, attempts) = fixture();
        let test = tests.iter().find(|t| t.id == "test1").unwrap();
        let ranked = rank(&key, test, &attempts, now());
        let view: Vec<_> = ranked.iter().map(|r| (r.rank, r.name.as_str(), r.physics, r.chemistry, r.maths, r.total)).collect();
        assert_eq!(
            view,
            vec![
                (1, "Asha", 8, 8, 8, 24),
                // tie on total: Dev wins on maths, both share rank 2
                (2, "Dev", 3, 4, 8, 15),
                (2, "Bilal", 8, 4, 3, 15),
                // numeric "7.50" == 7.5, blank maths scores 0
                (4, "Chen", 8, 3, 0, 11),
                // timed out without submitting: still counted
                (5, "Esha", -2, -2, -2, -6),
            ]
        );
        // "Farid" started 10 minutes ago and has not submitted: left out
        assert!(!ranked.iter().any(|r| r.name == "Farid"));
    }

    #[test]
    fn picks_tests() {
        let (tests, ..) = fixture();
        assert_eq!(pick_test(&tests, None, now()).unwrap().id, "test1");
        assert_eq!(pick_test(&tests, Some("sample"), now()).unwrap().id, "test0");
        assert_eq!(pick_test(&tests, Some("2"), now()).unwrap().id, "test2");
        assert_eq!(pick_test(&tests, Some("Test1"), now()).unwrap().id, "test1");
        assert!(pick_test(&tests, Some("9"), now()).is_none());
        assert_eq!(test_title("test0"), "Sample Mock Test");
        assert_eq!(test_title("test3"), "Mock Test 3");
    }

    #[test]
    fn renders_sample_card() {
        let (tests, key, attempts) = fixture();
        let test = tests.iter().find(|t| t.id == "test1").unwrap();
        let ranked = rank(&key, test, &attempts, now());
        let (board, rows) = card(test, &key, &ranked);
        assert_eq!(board.title, "Mock Test 1");
        assert_eq!(board.val_label, "SCORE / 24");
        assert_eq!(board.date, "05 Dec 2026");
        assert_eq!(rows[2].rank, 2);
        let png = crate::render::lb::render_board(&board, &rows).unwrap();
        assert_eq!(&png[1..4], b"PNG");
        // RENDER_OUT=dir cargo test  -> writes the card out for eyeballing
        if let Ok(dir) = std::env::var("RENDER_OUT") {
            std::fs::write(format!("{dir}/lb_mocks.png"), &png).unwrap();
        }
    }

    #[test]
    fn mcq_outcomes() {
        let q = Question { id: "q".into(), subject: "physics".into(), kind: "mcq".into(), correct: Some(2), answer: None };
        assert_eq!(outcome(&q, Some(&json!({"choice": 2}))), Outcome::Correct);
        assert_eq!(outcome(&q, Some(&json!({"choice": 1}))), Outcome::Incorrect);
        assert_eq!(outcome(&q, Some(&json!({}))), Outcome::Blank);
        assert_eq!(outcome(&q, None), Outcome::Blank);
    }
}
