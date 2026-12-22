//! JEE Main mock-test scores, read from the mock site's Firestore with a
//! read-only Google service account (see README.md: "Mock-test boards for the website").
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
const SITE: &str = "https://iteachchem-mocks.web.app/";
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
    /// dropped question (e.g. out of syllabus): +4 to anyone who answered it
    #[serde(default)]
    pub bonus: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Key {
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone)]
pub struct Attempt {
    pub uid: String,
    /// None for guests who never gave a name
    pub name: Option<String>,
    pub answers: HashMap<String, Value>,
    pub submitted: bool,
    /// taken after the test closed (`late: true`; old docs have no field = on time)
    pub late: bool,
    pub started_at: Option<DateTime<Utc>>,
    pub submitted_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Scored {
    pub rank: usize,
    pub name: String,
    /// taken after the weekend window closed
    pub late: bool,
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
    if q.bonus {
        return Outcome::Correct;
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
    // a late attempt starts after the window closed: only its own timer ends it
    let closes = if a.late { None } else { test.closes };
    let end = match (by_timer, closes) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    end.is_some_and(|end| now >= end)
}

/// Sort by total, then maths, then physics (the site's admin table order).
/// Equal totals share a rank, as on the site and the scores sheet.
/// `overall` false: the weekend board (attempts in the window only);
/// true: everyone who finished, late attempts included.
pub fn rank(key: &Key, test: &Test, attempts: &[Attempt], now: DateTime<Utc>, overall: bool) -> Vec<Scored> {
    let mut rows: Vec<Scored> = attempts
        .iter()
        .filter(|a| (overall || !a.late) && is_final(a, test, now))
        .map(|a| {
            let (physics, chemistry, maths) = score(key, &a.answers);
            Scored {
                rank: 0,
                name: a.name.clone().unwrap_or_else(|| "(no name)".into()),
                late: a.late,
                physics,
                chemistry,
                maths,
                total: physics + chemistry + maths,
            }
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

/// The leaderboard card for one test (top 10): the weekend board, or the overall one.
pub fn card(test: &Test, key: &Key, ranked: &[Scored], overall: bool) -> (crate::render::lb::Board, Vec<crate::render::lb::LbRow>) {
    use crate::render::lb::{Board, LbRow};
    let ist = chrono::FixedOffset::east_opt(5 * 3600 + 1800).expect("IST offset");
    let date = test.opens.map(|o| o.with_timezone(&ist).format("%d %b %Y").to_string()).unwrap_or_default();
    let cmd = match test.id.strip_prefix("test") {
        Some("0") => "+lb mocks sample".to_string(),
        Some(n) => format!("+lb mocks {n}"),
        None => format!("+lb mocks {}", test.id),
    };
    let board = Board {
        kicker: if overall { "JEE MAIN MOCKS".into() } else { "JEE MAIN MOCKS · IN THE WINDOW".into() },
        title: test_title(&test.id),
        date,
        val_label: format!("SCORE / {}", max_marks(key)),
        footer_left: format!(
            "{} {}attempt{}",
            ranked.len(),
            if overall { "" } else { "on-time " },
            if ranked.len() == 1 { "" } else { "s" }
        ),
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

/// The board as JSON for the mock-test site (names and marks only, no answers):
/// everyone who has taken the test. `overall` is the same board under its old name.
pub fn boards_json(test: &Test, key: &Key, attempts: &[Attempt], now: DateTime<Utc>) -> serde_json::Value {
    let rows = |ranked: Vec<Scored>| -> Vec<serde_json::Value> {
        ranked
            .into_iter()
            .take(100)
            .map(|r| {
                serde_json::json!({"rank": r.rank, "name": r.name, "late": r.late,
                    "physics": r.physics, "chemistry": r.chemistry, "maths": r.maths, "total": r.total})
            })
            .collect()
    };
    let overall = rank(key, test, attempts, now, true);
    let board = serde_json::json!({"count": overall.len(), "rows": rows(overall)});
    serde_json::json!({
        "test": test.id,
        "title": test_title(&test.id),
        "max": max_marks(key),
        "updated": now.to_rfc3339(),
        "board": board.clone(),
        "overall": board,
    })
}

// ---------- full CSV export (same columns as the scores sheet) ----------

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// JS-style number: 42.5, 180 (no trailing .0)
fn js_num(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// What the student entered: A-D for an MCQ, the typed value for a numerical, blank if unanswered.
fn given(q: &Question, a: Option<&Value>) -> String {
    let Some(a) = a else { return String::new() };
    if q.kind == "mcq" {
        let choice = a.get("choice").and_then(|c| c.as_i64().or_else(|| c.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)));
        return match choice {
            Some(c @ 0..=3) => ["A", "B", "C", "D"][c as usize].to_string(),
            Some(c) => c.to_string(),
            None => String::new(),
        };
    }
    match a.get("value") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Every attempt for a test, in progress or not, as the scores sheet lists them: rank, name,
/// started (IST), minutes, physics, chemistry, maths, total, submitted, report link, then an
/// answer and a marks column per question. Ranked by total, then maths, then physics; equal
/// totals share a rank. Late attempts come after every on-time row, ranked "late", so they
/// never move an on-time rank. No emails (attempts don't hold them).
pub fn full_csv(key: &Key, test: &Test, attempts: &[Attempt]) -> String {
    let ist = chrono::FixedOffset::east_opt(5 * 3600 + 1800).expect("IST offset");
    struct Row<'a> {
        a: &'a Attempt,
        p: i64,
        c: i64,
        m: i64,
        total: i64,
        rank: usize,
    }
    let mut rows: Vec<Row> = attempts
        .iter()
        .map(|a| {
            let (p, c, m) = score(key, &a.answers);
            Row { a, p, c, m, total: p + c + m, rank: 0 }
        })
        .collect();
    rows.sort_by(|x, y| {
        x.a.late
            .cmp(&y.a.late)
            .then(y.total.cmp(&x.total))
            .then(y.m.cmp(&x.m))
            .then(y.p.cmp(&x.p))
            .then(x.a.name.cmp(&y.a.name))
            .then(x.a.uid.cmp(&y.a.uid))
    });
    // late rows sit at the end, so on-time ranks come out exactly as without them
    for i in 0..rows.len() {
        rows[i].rank = if i > 0 && rows[i].total == rows[i - 1].total { rows[i - 1].rank } else { i + 1 };
    }

    let mut head: Vec<String> = ["rank", "name", "started (IST)", "minutes", "physics", "chemistry", "maths", "total", "submitted", "late", "report link"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for q in &key.questions {
        head.push(format!("{} answer", q.id));
        head.push(format!("{} marks", q.id));
    }
    let mut out = head.iter().map(|h| csv_field(h)).collect::<Vec<_>>().join(",") + "\n";

    for r in &rows {
        let a = r.a;
        let started = a.started_at.map(|t| t.with_timezone(&ist).format("%d %b %H:%M").to_string()).unwrap_or_default();
        let minutes = match (a.started_at, a.submitted_at.or(a.updated_at)) {
            (Some(t0), Some(t1)) => {
                let m = ((t1 - t0).num_milliseconds() as f64 / 6000.0).round() / 10.0;
                js_num(test.minutes.map_or(m, |cap| m.min(cap as f64)))
            }
            _ => String::new(),
        };
        let mut cells = vec![
            if a.late { "late".to_string() } else { r.rank.to_string() },
            a.name.clone().unwrap_or_default(),
            started,
            minutes,
            r.p.to_string(),
            r.c.to_string(),
            r.m.to_string(),
            r.total.to_string(),
            if a.submitted { "yes" } else { "no" }.to_string(),
            if a.late { "yes" } else { "no" }.to_string(),
            format!("{SITE}#r/{}__{}", test.id, a.uid),
        ];
        for q in &key.questions {
            let ans = a.answers.get(&q.id);
            cells.push(given(q, ans));
            cells.push(
                match outcome(q, ans) {
                    Outcome::Correct => 4,
                    Outcome::Incorrect => -1,
                    Outcome::Blank => 0,
                }
                .to_string(),
            );
        }
        out += &(cells.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(",") + "\n");
    }
    out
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
                    // the doc id is {testId}__{uid}; older docs may lack the uid field
                    uid: f_str(d, "uid")
                        .unwrap_or_else(|| doc_id(d).split_once("__").map(|(_, u)| u.to_string()).unwrap_or_default()),
                    name: f_str(d, "name").filter(|n| !n.trim().is_empty()),
                    answers: f_str(d, "answers").and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default(),
                    submitted: f_bool(d, "submitted"),
                    late: f_bool(d, "late"),
                    started_at: f_time(d, "startedAt"),
                    submitted_at: f_time(d, "submittedAt"),
                    updated_at: f_time(d, "updatedAt"),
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
        assert_eq!(attempts.len(), 7);
        // only Gita's doc has late: true; the others have no late field
        let late: Vec<&str> = attempts.iter().filter(|a| a.late).filter_map(|a| a.name.as_deref()).collect();
        assert_eq!(late, vec!["Gita"]);
    }

    #[test]
    fn late_attempts_stay_off_the_card() {
        let (tests, key, attempts) = fixture();
        let test = tests.iter().find(|t| t.id == "test1").unwrap();
        // Gita took it after the close with full marks: not ranked, not counted
        let after_close = DateTime::parse_from_rfc3339("2026-12-05T16:00:00Z").unwrap().with_timezone(&Utc);
        let ranked = rank(&key, test, &attempts, after_close, false);
        assert!(!ranked.iter().any(|r| r.name == "Gita"));
        assert_eq!(ranked[0].name, "Asha");
        assert_eq!(ranked[0].rank, 1);
        // Asha, Dev, Bilal, Chen, Esha and (now timed out) Farid
        assert_eq!(ranked.len(), 6);
        let (board, _) = card(test, &key, &ranked, false);
        assert_eq!(board.footer_left, "6 on-time attempts");
        assert!(board.kicker.ends_with("IN THE WINDOW"));
        // the overall board counts her, joint first with Asha
        let overall = rank(&key, test, &attempts, after_close, true);
        assert_eq!(overall.len(), 7);
        let gita = overall.iter().find(|r| r.name == "Gita").unwrap();
        assert!(gita.late);
        assert_eq!(gita.rank, 1);
        let (board, _) = card(test, &key, &overall, true);
        assert_eq!(board.footer_left, "7 attempts");
        let json = boards_json(test, &key, &attempts, after_close);
        assert_eq!(json["board"]["count"], 7);
        assert_eq!(json["overall"]["count"], 7);
        assert!(json.get("weekend").is_none());
        assert!(json["overall"]["rows"][0].get("answers").is_none());
    }

    #[test]
    fn scores_and_ranks_like_the_site() {
        let (tests, key, attempts) = fixture();
        let test = tests.iter().find(|t| t.id == "test1").unwrap();
        let ranked = rank(&key, test, &attempts, now(), false);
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
        let ranked = rank(&key, test, &attempts, now(), false);
        let (board, rows) = card(test, &key, &ranked, false);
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
    fn full_csv_lists_every_attempt() {
        let (tests, key, mut attempts) = fixture();
        let test = tests.iter().find(|t| t.id == "test1").unwrap();
        // a guest with no name, and a name that needs quoting
        attempts[5].name = None;
        attempts[2].name = Some("Chen, \"CJ\"".into());
        let csv = full_csv(&key, test, &attempts);
        let lines: Vec<&str> = csv.lines().collect();
        assert_eq!(
            lines[0],
            "rank,name,started (IST),minutes,physics,chemistry,maths,total,submitted,late,report link,\
             p1 answer,p1 marks,p2 answer,p2 marks,c1 answer,c1 marks,c2 answer,c2 marks,m1 answer,m1 marks,m2 answer,m2 marks"
        );
        // all 7 attempts, the in-progress and late ones included
        assert_eq!(lines.len(), 8);
        assert_eq!(
            lines[1],
            "1,Asha,05 Dec 09:05,145,8,8,8,24,yes,no,https://iteachchem-mocks.web.app/#r/test1__u1,\
             B,4,7.5,4,A,4,12,4,D,4,-2,4"
        );
        // tie on 15: Dev (more maths) above Bilal, same rank
        assert!(lines[2].starts_with("2,Dev,"));
        assert!(lines[3].starts_with("2,Bilal,"));
        assert!(lines[3].contains(",A,4,,0,"), "blank c2 answer: {}", lines[3]);
        assert!(lines[4].starts_with("4,\"Chen, \"\"CJ\"\"\",05 Dec 09:15,135,8,3,0,11,yes,no,"));
        // Farid (no name, still in progress, minutes from updatedAt) and Esha (timed out) are both listed
        assert!(lines.iter().any(|l| l.starts_with("5,,05 Dec 17:20,0,4,0,0,4,no,no,https://iteachchem-mocks.web.app/#r/test1__u6,B,4")));
        assert!(lines.iter().any(|l| l.contains(",Esha,") && l.contains(",-6,no,no,")));
        // Gita (late, full marks) comes after every on-time row and doesn't take rank 1
        assert_eq!(
            lines[7],
            "late,Gita,05 Dec 19:30,60,8,8,8,24,yes,yes,https://iteachchem-mocks.web.app/#r/test1__u7,\
             B,4,7.5,4,A,4,12,4,D,4,-2,4"
        );
        assert!(lines[6].starts_with("6,") && lines[6].contains(",Esha,"));
        assert!(!csv.contains('@'));
    }

    #[test]
    fn mcq_outcomes() {
        let q = Question { id: "q".into(), subject: "physics".into(), kind: "mcq".into(), correct: Some(2), answer: None, bonus: false };
        assert_eq!(outcome(&q, Some(&json!({"choice": 2}))), Outcome::Correct);
        assert_eq!(outcome(&q, Some(&json!({"choice": 1}))), Outcome::Incorrect);
        assert_eq!(outcome(&q, Some(&json!({}))), Outcome::Blank);
        assert_eq!(outcome(&q, None), Outcome::Blank);
    }

    #[test]
    fn bonus_question_gives_marks_to_any_answer() {
        let q = Question { id: "q".into(), subject: "physics".into(), kind: "mcq".into(), correct: Some(2), answer: None, bonus: true };
        assert_eq!(outcome(&q, Some(&json!({"choice": 1}))), Outcome::Correct);
        assert_eq!(outcome(&q, Some(&json!({"choice": 2}))), Outcome::Correct);
        assert_eq!(outcome(&q, None), Outcome::Blank);
        let k: Key = serde_json::from_value(json!({"questions": [
            {"id": "a", "subject": "physics", "type": "mcq", "correct": 0, "bonus": true},
            {"id": "b", "subject": "physics", "type": "mcq", "correct": 0}]})).unwrap();
        assert!(k.questions[0].bonus && !k.questions[1].bonus);
    }
}
