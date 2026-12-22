//! Daily quiz: one question per subject every day except `reveal_only_weekday`,
//! posted in one channel a few minutes apart, each with its own answer buttons
//! and discussion thread. Every evening the bot first puts the answer and
//! solution inside each open question's thread and credits `+lb quiz`, then
//! posts the new questions (none on the reveal-only day).
//!
//! Questions and keys live only in Turso (`quiz_bank`), loaded by staff with
//! `+quiz load` and the day files (`YYYY-MM-DD.json`), because this repo is public.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail};
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, NaiveTime, Utc, Weekday};
use poise::serenity_prelude as serenity;
use serde::Deserialize;

use crate::config::{Config, QuizConfig};
use crate::db::{Db, Row, Value};

const LETTERS: [&str; 4] = ["A", "B", "C", "D"];
const TICK: Duration = Duration::from_secs(30);
const LIMIT: usize = 2000;

// ---------- day files ----------

/// One day file: `YYYY-MM-DD.json`, the date taken from the file name.
#[derive(Debug, Clone, Deserialize)]
pub struct DayFile {
    pub questions: Vec<DayQuestion>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DayQuestion {
    pub subject: String,
    /// "mcq" or "numerical"
    #[serde(rename = "type")]
    pub kind: String,
    /// "A"-"D" for mcq, a number for numerical
    pub key: String,
    /// the question message, Discord markdown
    pub post: String,
    /// the answer and solution, Discord markdown
    pub reveal: String,
    /// set when the question was already posted (by the PC runner)
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub reveal_id: Option<String>,
}

/// One question ready for the bank.
#[derive(Debug, Clone, PartialEq)]
pub struct BankItem {
    pub qid: String,
    pub date: String,
    pub subject: String,
    pub kind: String,
    pub key: String,
    pub post: String,
    pub reveal: String,
    /// (message, thread, revealed) when it was posted before the bot took over
    pub posted: Option<(u64, u64, bool)>,
}

/// The date in a day file's name, e.g. "2026-12-15.json".
pub fn file_date(name: &str) -> Option<NaiveDate> {
    let stem = name.rsplit(['/', '\\']).next()?.strip_suffix(".json")?;
    NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()
}

/// The PC runner's posts end with a poll or spoiler instruction; the bot has buttons instead.
pub fn strip_instructions(post: &str) -> String {
    let mut paras: Vec<&str> = post.trim().split("\n\n").collect();
    while let Some(last) = paras.last() {
        let l = last.trim_start();
        if l.starts_with("Vote in the poll") || l.starts_with("Reply in the thread") {
            paras.pop();
        } else {
            break;
        }
    }
    paras.join("\n\n")
}

/// Turn a day file into bank items, or the problems that stop it loading.
pub fn day_items(name: &str, file: &DayFile, subjects: &[String]) -> Result<Vec<BankItem>, Vec<String>> {
    let Some(date) = file_date(name) else {
        return Err(vec![format!("{name}: the file name must be the date, like 2026-12-15.json")]);
    };
    let date = date.to_string();
    let mut errs = Vec::new();
    let mut items = Vec::new();
    for q in &file.questions {
        let subject = q.subject.trim().to_lowercase();
        let tag = format!("{date} {subject}");
        if !subjects.contains(&subject) {
            errs.push(format!("{tag}: subject is not in [quiz] subjects"));
        }
        if items.iter().any(|i: &BankItem| i.subject == subject) {
            errs.push(format!("{tag}: two questions for one subject"));
        }
        let key = q.key.trim().to_string();
        let kind = match q.kind.trim() {
            "mcq" => {
                if !LETTERS.contains(&key.to_uppercase().as_str()) {
                    errs.push(format!("{tag}: mcq key must be A, B, C or D"));
                }
                "mcq"
            }
            "numerical" | "numeric" => {
                if key.parse::<f64>().is_err() {
                    errs.push(format!("{tag}: numerical key must be a number"));
                }
                "numerical"
            }
            other => {
                errs.push(format!("{tag}: type '{other}' must be mcq or numerical"));
                "mcq"
            }
        };
        let post = strip_instructions(&q.post);
        if post.is_empty() || q.reveal.trim().is_empty() {
            errs.push(format!("{tag}: empty post or reveal"));
        }
        if post.chars().count() > 1700 {
            errs.push(format!("{tag}: post is over 1700 characters"));
        }
        let id = |s: &Option<String>| s.as_deref().and_then(|v| v.trim().parse::<u64>().ok());
        let posted = id(&q.message_id).map(|m| (m, id(&q.thread_id).unwrap_or(m), q.reveal_id.is_some()));
        items.push(BankItem {
            qid: format!("{date}-{subject}"),
            date: date.clone(),
            subject,
            kind: kind.into(),
            key: if kind == "mcq" { key.to_uppercase() } else { key },
            post,
            reveal: q.reveal.trim().to_string(),
            posted,
        });
    }
    if errs.is_empty() {
        Ok(items)
    } else {
        Err(errs)
    }
}

// ---------- time ----------

pub fn ist() -> FixedOffset {
    FixedOffset::east_opt(5 * 3600 + 1800).unwrap()
}

pub fn ist_now() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&ist())
}

pub fn parse_hhmm(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

/// The day with reveals but no new questions, if any ("Sun", "sunday"; "" = none).
pub fn reveal_only_day(qc: &QuizConfig) -> Option<Weekday> {
    qc.reveal_only_weekday.trim().parse().ok()
}

/// Whether new questions go out on `date` (reveals go out every day).
pub fn posts_new(qc: &QuizConfig, date: NaiveDate) -> bool {
    Some(date.weekday()) != reveal_only_day(qc)
}

fn subject_name(s: &str) -> String {
    match s {
        "maths" | "math" | "mathematics" => "Maths".into(),
        _ => {
            let mut c = s.chars();
            c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
        }
    }
}

// ---------- rows ----------

fn get_s(r: &Row, k: &str) -> String {
    r.get(k).map(|v| v.as_str().to_string()).unwrap_or_default()
}

fn get_i(r: &Row, k: &str) -> i64 {
    r.get(k).map_or(0, |v| v.as_i64())
}

/// mcq: the letter; numerical: the number, within a small tolerance.
pub fn is_correct(kind: &str, key: &str, given: &str) -> bool {
    if kind == "mcq" {
        return key.trim().eq_ignore_ascii_case(given.trim());
    }
    let k: Option<f64> = key.trim().parse().ok();
    let g: Option<f64> = given.trim().replace(',', "").parse().ok();
    match (k, g) {
        (Some(k), Some(g)) => (k - g).abs() <= 1e-6_f64.max(k.abs() * 1e-9),
        _ => false,
    }
}

// ---------- messages ----------

/// The question message text: the day file's post and the bot's answer line.
pub fn question_text(q: &Row, time: &str) -> String {
    let how = if get_s(q, "kind") == "mcq" {
        "Answer with the buttons below"
    } else {
        "Press **Answer** below and type the number"
    };
    format!(
        "{}\n\n{how}. One try; only you see your choice. Answer + solution in the thread tomorrow at {time}.",
        get_s(q, "post")
    )
}

pub fn buttons(q: &Row) -> Vec<serenity::CreateActionRow> {
    let qid = get_s(q, "qid");
    let btns: Vec<serenity::CreateButton> = if get_s(q, "kind") == "mcq" {
        LETTERS
            .iter()
            .enumerate()
            .map(|(i, l)| serenity::CreateButton::new(format!("dq:{qid}:{i}")).label(*l).style(serenity::ButtonStyle::Secondary))
            .collect()
    } else {
        vec![serenity::CreateButton::new(format!("dq:{qid}:n")).label("Answer").style(serenity::ButtonStyle::Primary)]
    };
    vec![serenity::CreateActionRow::Buttons(btns)]
}

/// The reveal text, with "N of M got it right" when the bot took answers,
/// and for an MCQ how many chose each option.
pub fn reveal_text(q: &Row, counts: Option<(i64, i64)>, split: Option<[i64; 4]>) -> String {
    let mut text = get_s(q, "reveal");
    if let Some((right, total)) = counts.filter(|c| c.1 > 0) {
        text.push_str("\n\n");
        text.push_str(&stats_text(right, total, split));
    }
    text
}

/// "**5 of 12** got it right." plus, for an MCQ, "A: 2 | B: 5 | C: 3 | D: 2".
pub fn stats_text(right: i64, total: i64, split: Option<[i64; 4]>) -> String {
    let mut text = format!("**{right} of {total}** got it right.");
    if let Some(split) = split {
        let parts: Vec<String> = LETTERS.iter().zip(split).map(|(l, n)| format!("{l}: {n}")).collect();
        text.push_str(&format!("\nAnswers: {}", parts.join(" | ")));
    }
    text
}

/// Discord's 2000-character limit: split at paragraph, then line, breaks.
pub fn split_message(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.split_inclusive('\n') {
        if cur.chars().count() + line.chars().count() > LIMIT && !cur.is_empty() {
            out.push(cur.trim_end().to_string());
            cur.clear();
        }
        if line.chars().count() > LIMIT {
            let chars: Vec<char> = line.chars().collect();
            for chunk in chars.chunks(LIMIT) {
                out.push(chunk.iter().collect());
            }
            continue;
        }
        cur.push_str(line);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim_end().to_string());
    }
    out
}

// ---------- database ----------

pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS quiz_bank (
        qid       TEXT PRIMARY KEY,
        date      TEXT NOT NULL,
        subject   TEXT NOT NULL,
        kind      TEXT NOT NULL,
        key       TEXT NOT NULL,
        post      TEXT NOT NULL,
        reveal    TEXT NOT NULL,
        loaded_at TEXT
    )",
    "CREATE INDEX IF NOT EXISTS idx_quiz_bank_date ON quiz_bank (date, subject)",
    "CREATE TABLE IF NOT EXISTS quiz_posts (
        qid        TEXT    PRIMARY KEY,
        channel_id TEXT    NOT NULL,
        message_id TEXT    NOT NULL,
        thread_id  TEXT,
        posted_at  TEXT    NOT NULL,
        revealed   INTEGER NOT NULL DEFAULT 0,
        ours       INTEGER NOT NULL DEFAULT 1,
        votes_done INTEGER NOT NULL DEFAULT 0
    )",
    "CREATE TABLE IF NOT EXISTS quiz_answers (
        qid      TEXT    NOT NULL,
        user_id  TEXT    NOT NULL,
        username TEXT    NOT NULL,
        answer   TEXT    NOT NULL,
        correct  INTEGER NOT NULL,
        at       TEXT    NOT NULL,
        PRIMARY KEY (qid, user_id)
    )",
];

fn now_str() -> String {
    Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl Db {
    /// Remove a date's questions that were never posted (a day file with no questions).
    /// Returns how many were removed. Posted ones stay, so their reveal still happens.
    pub async fn quiz_clear(&self, date: &str) -> anyhow::Result<i64> {
        let n = self
            .query(
                "SELECT COUNT(*) AS n FROM quiz_bank WHERE date = ? AND qid NOT IN (SELECT qid FROM quiz_posts)",
                &[date.into()],
            )
            .await?
            .first()
            .map(|r| get_i(r, "n"))
            .unwrap_or(0);
        self.run_stmts(vec![Db::stmt(
            "DELETE FROM quiz_bank WHERE date = ? AND qid NOT IN (SELECT qid FROM quiz_posts)",
            &[date.into()],
        )])
        .await?;
        Ok(n)
    }

    /// Add or update questions. Ones posted before the bot took over are recorded
    /// as posted (and revealed, if they were), so the bot never posts them again.
    pub async fn quiz_upsert(&self, items: &[BankItem], channel: u64) -> anyhow::Result<()> {
        let loaded = now_str();
        let mut stmts = Vec::new();
        for q in items {
            stmts.push(Db::stmt(
                "INSERT INTO quiz_bank (qid, date, subject, kind, key, post, reveal, loaded_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT (qid) DO UPDATE SET
                     date = excluded.date, subject = excluded.subject, kind = excluded.kind, key = excluded.key,
                     post = excluded.post, reveal = excluded.reveal, loaded_at = excluded.loaded_at",
                &[
                    q.qid.as_str().into(),
                    q.date.as_str().into(),
                    q.subject.as_str().into(),
                    q.kind.as_str().into(),
                    q.key.as_str().into(),
                    q.post.as_str().into(),
                    q.reveal.as_str().into(),
                    loaded.as_str().into(),
                ],
            ));
            if let Some((message, thread, revealed)) = q.posted {
                stmts.push(Db::stmt(
                    "INSERT INTO quiz_posts (qid, channel_id, message_id, thread_id, posted_at, revealed, ours)
                     VALUES (?, ?, ?, ?, ?, ?, 0)
                     ON CONFLICT (qid) DO UPDATE SET revealed = MAX(quiz_posts.revealed, excluded.revealed)",
                    &[
                        q.qid.as_str().into(),
                        channel.to_string().into(),
                        message.to_string().into(),
                        thread.to_string().into(),
                        loaded.as_str().into(),
                        i64::from(revealed).into(),
                    ],
                ));
            }
        }
        for chunk in stmts.chunks(20) {
            self.run_stmts(chunk.to_vec()).await?;
        }
        Ok(())
    }

    pub async fn quiz_question(&self, qid: &str) -> anyhow::Result<Option<Row>> {
        Ok(self.query("SELECT * FROM quiz_bank WHERE qid = ?", &[qid.into()]).await?.into_iter().next())
    }

    /// The questions of a date, in no particular order.
    pub async fn quiz_day(&self, date: &str) -> anyhow::Result<Vec<Row>> {
        self.query(
            "SELECT b.*, p.message_id, p.revealed FROM quiz_bank b LEFT JOIN quiz_posts p ON p.qid = b.qid WHERE b.date = ?",
            &[date.into()],
        )
        .await
    }

    /// Today's question of a subject, if it has not been posted.
    pub async fn quiz_unposted(&self, date: &str, subject: &str) -> anyhow::Result<Option<Row>> {
        Ok(self
            .query(
                "SELECT * FROM quiz_bank b WHERE date = ? AND subject = ?
                 AND NOT EXISTS (SELECT 1 FROM quiz_posts p WHERE p.qid = b.qid)",
                &[date.into(), subject.into()],
            )
            .await?
            .into_iter()
            .next())
    }

    /// Dates from `from` on that still have unposted questions.
    pub async fn quiz_upcoming(&self, from: &str) -> anyhow::Result<Vec<Row>> {
        self.query(
            "SELECT date, COUNT(*) AS n FROM quiz_bank b WHERE date >= ?
             AND NOT EXISTS (SELECT 1 FROM quiz_posts p WHERE p.qid = b.qid)
             GROUP BY date ORDER BY date",
            &[from.into()],
        )
        .await
    }

    /// Posted, not yet revealed questions of a subject from before `today`.
    pub async fn quiz_open(&self, subject: &str, today: &str) -> anyhow::Result<Vec<Row>> {
        self.query(
            "SELECT b.*, p.channel_id, p.message_id, p.thread_id, p.ours FROM quiz_posts p
             JOIN quiz_bank b ON b.qid = p.qid
             WHERE b.subject = ? AND b.date < ? AND p.revealed = 0 ORDER BY b.date",
            &[subject.into(), today.into()],
        )
        .await
    }

    pub async fn quiz_post_state(&self, qid: &str) -> anyhow::Result<Option<i64>> {
        let rows = self.query("SELECT revealed FROM quiz_posts WHERE qid = ?", &[qid.into()]).await?;
        Ok(rows.first().map(|r| get_i(r, "revealed")))
    }

    pub async fn quiz_record_post(&self, qid: &str, channel: u64, message: u64, thread: Option<u64>) -> anyhow::Result<()> {
        self.query(
            "INSERT INTO quiz_posts (qid, channel_id, message_id, thread_id, posted_at) VALUES (?, ?, ?, ?, ?)",
            &[
                qid.into(),
                channel.to_string().into(),
                message.to_string().into(),
                thread.map_or(Value::Null, |t| t.to_string().into()),
                now_str().into(),
            ],
        )
        .await?;
        Ok(())
    }

    /// Store one answer. Ok(None) when stored; Ok(Some(earlier)) when this user had answered.
    pub async fn quiz_answer(&self, qid: &str, user: u64, name: &str, answer: &str, correct: bool) -> anyhow::Result<Option<String>> {
        let inserted = self
            .query(
                "INSERT INTO quiz_answers (qid, user_id, username, answer, correct, at) VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT (qid, user_id) DO NOTHING RETURNING qid",
                &[qid.into(), user.to_string().into(), name.into(), answer.into(), i64::from(correct).into(), now_str().into()],
            )
            .await?;
        if !inserted.is_empty() {
            return Ok(None);
        }
        let rows = self
            .query("SELECT answer FROM quiz_answers WHERE qid = ? AND user_id = ?", &[qid.into(), user.to_string().into()])
            .await?;
        Ok(Some(rows.first().map(|r| get_s(r, "answer")).unwrap_or_default()))
    }

    /// Close a question and credit everyone who answered it. Returns (right, total),
    /// or None when it was already closed, so a repeat never credits twice.
    pub async fn quiz_close(&self, qid: &str) -> anyhow::Result<Option<(i64, i64)>> {
        let closed = self
            .query("UPDATE quiz_posts SET revealed = 1 WHERE qid = ? AND revealed = 0 RETURNING qid", &[qid.into()])
            .await?;
        if closed.is_empty() {
            return Ok(None);
        }
        self.quiz_credit(qid).await?;
        let rows = self
            .query("SELECT COUNT(*) AS n, COALESCE(SUM(correct), 0) AS c FROM quiz_answers WHERE qid = ?", &[qid.into()])
            .await?;
        let r = rows.first();
        Ok(Some((r.map_or(0, |r| get_i(r, "c")), r.map_or(0, |r| get_i(r, "n")))))
    }

    /// How many chose A, B, C and D on an MCQ.
    pub async fn quiz_split(&self, qid: &str) -> anyhow::Result<[i64; 4]> {
        let rows = self
            .query("SELECT UPPER(answer) AS a, COUNT(*) AS n FROM quiz_answers WHERE qid = ? GROUP BY UPPER(answer)", &[qid.into()])
            .await?;
        let mut split = [0i64; 4];
        for r in &rows {
            if let Some(i) = LETTERS.iter().position(|l| *l == get_s(r, "a")) {
                split[i] = get_i(r, "n");
            }
        }
        Ok(split)
    }

    /// Credit every stored answer of a question to user_stats. Callers make sure
    /// this runs once per question.
    pub async fn quiz_credit(&self, qid: &str) -> anyhow::Result<()> {
        self.query(
            "INSERT INTO user_stats (user_id, username, questions_attempted, questions_solved, points)
             SELECT user_id, username, 1, correct, correct FROM quiz_answers WHERE qid = ?
             ON CONFLICT (user_id) DO UPDATE SET
                 username            = excluded.username,
                 questions_attempted = user_stats.questions_attempted + 1,
                 questions_solved    = user_stats.questions_solved + excluded.questions_solved,
                 points              = user_stats.points + excluded.points",
            &[qid.into()],
        )
        .await?;
        Ok(())
    }

    pub async fn meta_get(&self, key: &str) -> anyhow::Result<Option<String>> {
        let rows = self.query("SELECT value FROM bot_meta WHERE key = ?", &[key.into()]).await?;
        Ok(rows.first().map(|r| get_s(r, "value")))
    }

    pub async fn meta_set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.query(
            "INSERT INTO bot_meta (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            &[key.into(), value.into()],
        )
        .await?;
        Ok(())
    }
}

// ---------- poll votes from the PC runner's posts ----------

/// Everyone who voted in a Discord poll on `message`, as (user id, name, letter).
async fn poll_voters(channel: u64, message: u64) -> anyhow::Result<Vec<(u64, String, &'static str)>> {
    let token = std::env::var("BOT_TOKEN")?;
    let client = reqwest::Client::new();
    let mut out = Vec::new();
    for (i, letter) in LETTERS.iter().enumerate() {
        let mut after = 0u64;
        loop {
            let url = format!(
                "https://discord.com/api/v10/channels/{channel}/polls/{message}/answers/{}?limit=100&after={after}",
                i + 1
            );
            let resp = client.get(&url).header("Authorization", format!("Bot {token}")).send().await?;
            if resp.status().as_u16() == 404 {
                return Ok(out); // not a poll (or gone)
            }
            let resp = resp.error_for_status()?;
            let body: serde_json::Value = resp.json().await?;
            let users = body["users"].as_array().cloned().unwrap_or_default();
            for u in &users {
                if u["bot"].as_bool() == Some(true) {
                    continue;
                }
                if let Some(id) = u["id"].as_str().and_then(|s| s.parse().ok()) {
                    out.push((id, u["username"].as_str().unwrap_or("").to_string(), *letter));
                }
            }
            match users.last().and_then(|u| u["id"].as_str()).and_then(|s| s.parse().ok()) {
                Some(last) if users.len() == 100 => after = last,
                _ => break,
            }
        }
    }
    Ok(out)
}

/// Store a PC-posted mcq's poll votes as answers (once). Returns how many were new.
async fn import_votes(db: &Db, q: &Row) -> anyhow::Result<usize> {
    if get_s(q, "kind") != "mcq" {
        return Ok(0);
    }
    let qid = get_s(q, "qid");
    let voters = poll_voters(get_s(q, "channel_id").parse()?, get_s(q, "message_id").parse()?).await?;
    let mut new = 0;
    for (id, name, letter) in voters {
        let correct = is_correct("mcq", &get_s(q, "key"), letter);
        if db.quiz_answer(&qid, id, &name, letter, correct).await?.is_none() {
            new += 1;
        }
    }
    Ok(new)
}

/// PC posts revealed before the bot took over: import their poll votes and credit
/// them once. Posts still open get their votes at their reveal instead.
pub async fn import_old_polls(db: &Db) -> anyhow::Result<Vec<String>> {
    let rows = db
        .query(
            "SELECT b.*, p.channel_id, p.message_id FROM quiz_posts p JOIN quiz_bank b ON b.qid = p.qid
             WHERE p.ours = 0 AND p.revealed = 1 AND p.votes_done = 0 ORDER BY b.date",
            &[],
        )
        .await?;
    let mut report = Vec::new();
    for q in rows {
        let qid = get_s(&q, "qid");
        let n = import_votes(db, &q).await?;
        let claimed = db
            .query("UPDATE quiz_posts SET votes_done = 1 WHERE qid = ? AND votes_done = 0 RETURNING qid", &[qid.as_str().into()])
            .await?;
        if !claimed.is_empty() {
            db.quiz_credit(&qid).await?;
            report.push(format!("{qid} {n}"));
        }
    }
    Ok(report)
}

// ---------- bank channel and status ----------

const BANK_SEEN: &str = "quiz_bank_seen";

/// Load the day files uploaded to the bank channel since the last sync, then post
/// what was loaded and the queue there. Returns a short summary, or None when
/// there was nothing new.
pub async fn sync_bank(http: &serenity::Http, db: &Db, qc: &QuizConfig) -> anyhow::Result<Option<String>> {
    if qc.bank_channel_id == 0 {
        return Ok(None);
    }
    let channel = serenity::ChannelId::new(qc.bank_channel_id);
    let seen: u64 = db.meta_get(BANK_SEEN).await?.and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut msgs = channel.messages(http, serenity::GetMessages::new().limit(100)).await?;
    msgs.retain(|m| m.id.get() > seen);
    if msgs.is_empty() {
        return Ok(None);
    }
    msgs.sort_by_key(|m| m.id);
    let newest = msgs.last().map(|m| m.id.get()).unwrap_or(seen);
    let mut loaded: Vec<String> = Vec::new();
    let mut problems: Vec<String> = Vec::new();
    for m in msgs.iter().filter(|m| qc.bank_author_ids.contains(&m.author.id.get())) {
        for a in m.attachments.iter().filter(|a| a.filename.ends_with(".json")) {
            let file: DayFile = match a.download().await.map_err(anyhow::Error::from).and_then(|b| Ok(serde_json::from_slice(&b)?)) {
                Ok(f) => f,
                Err(e) => {
                    problems.push(format!("{}: {e}", a.filename));
                    continue;
                }
            };
            // a day file with no questions takes that date off the schedule
            if file.questions.is_empty() {
                match file_date(&a.filename) {
                    Some(d) => {
                        let n = db.quiz_clear(&d.to_string()).await?;
                        loaded.push(format!("{d} (cleared, {n} questions removed)"));
                    }
                    None => problems.push(format!("{}: the file name must be the date, like 2026-12-15.json", a.filename)),
                }
                continue;
            }
            match day_items(&a.filename, &file, &qc.subjects) {
                Ok(items) => {
                    db.quiz_upsert(&items, qc.channel_id).await?;
                    let posted = items.iter().filter(|i| i.posted.is_some()).count();
                    loaded.push(match (items.first(), posted) {
                        (Some(i), 0) => i.date.clone(),
                        (Some(i), n) => format!("{} ({n} already posted)", i.date),
                        (None, _) => a.filename.clone(),
                    });
                }
                Err(mut e) => problems.append(&mut e),
            }
        }
    }
    db.meta_set(BANK_SEEN, &newest.to_string()).await?;
    if loaded.is_empty() && problems.is_empty() {
        return Ok(None);
    }
    let mut text = String::new();
    match import_old_polls(db).await {
        Ok(r) if !r.is_empty() => text.push_str(&format!("Poll votes credited (question, new answers): {}.\n", r.join(", "))),
        Ok(_) => {}
        Err(e) => text.push_str(&format!("Poll votes not imported: {e}\n")),
    }
    if !loaded.is_empty() {
        text.push_str(&format!("Loaded: {}.\n", loaded.join(", ")));
    }
    if !problems.is_empty() {
        text.push_str(&format!("Not loaded ({}):\n{}\n", problems.len(), problems.iter().take(10).cloned().collect::<Vec<_>>().join("\n")));
    }
    text.push_str(&status_text(db, qc).await);
    for part in split_message(&text) {
        if let Err(e) = channel.send_message(http, serenity::CreateMessage::new().content(part)).await {
            tracing::warn!("quiz: could not post the bank status: {e}");
        }
    }
    Ok(Some(text))
}

/// The queue and the open questions, as `+quiz status` shows them.
pub async fn status_text(db: &Db, qc: &QuizConfig) -> String {
    let now = ist_now();
    let today = now.date_naive().to_string();
    let mut lines = vec![if qc.channel_id == 0 {
        "Daily quiz is **off**: set `[quiz] channel_id` in config.toml.".to_string()
    } else {
        format!(
            "Posts at **{} IST** in <#{}>, {} s apart; reveals only, no new questions on: {}.",
            qc.post_time,
            qc.channel_id,
            qc.gap_secs,
            reveal_only_day(qc).map_or("none".to_string(), |d| d.to_string())
        )
    }];
    let last = db.meta_get(LAST_DAY).await.ok().flatten().unwrap_or_else(|| "never".into());
    lines.push(format!("Last daily run: {last}. Today: {today}."));
    match db.quiz_upcoming(&today).await {
        Ok(days) if !days.is_empty() => {
            let list: Vec<String> = days.iter().map(|r| format!("{} ({})", get_s(r, "date"), get_i(r, "n"))).collect();
            lines.push(format!("Queued: {}", list.join(", ")));
        }
        Ok(_) => lines.push("Queued: **nothing**. Upload the next day files.".into()),
        Err(e) => lines.push(format!("Queued: couldn't read ({e}).")),
    }
    for s in &qc.subjects {
        let open = db.quiz_open(s, "9999-12-31").await.unwrap_or_default();
        let mut line = format!("{s}: {} waiting for the reveal", open.len());
        for q in &open {
            let qid = get_s(q, "qid");
            let n = db
                .query("SELECT COUNT(*) AS n FROM quiz_answers WHERE qid = ?", &[qid.as_str().into()])
                .await
                .ok()
                .and_then(|r| r.first().map(|r| get_i(r, "n")))
                .unwrap_or(0);
            line.push_str(&format!(" ({}: {n} answers so far)", get_s(q, "date")));
        }
        lines.push(line);
    }
    lines.join("\n")
}

// ---------- posting ----------

const LAST_DAY: &str = "quiz_last_day";

/// Checks every 30 s; at `post_time` (IST) runs that day's cycle once.
pub async fn scheduler(http: Arc<serenity::Http>, db: Db, config: Arc<Config>) {
    let qc = &config.quiz;
    if qc.channel_id == 0 {
        tracing::info!("quiz: off ([quiz] channel_id is 0)");
        return;
    }
    let Some(at) = parse_hhmm(&qc.post_time) else {
        tracing::error!("quiz: post_time '{}' is not HH:MM; daily quiz off", qc.post_time);
        return;
    };
    tracing::info!("quiz: daily at {} IST in channel {}, reveal only on {:?}", qc.post_time, qc.channel_id, reveal_only_day(qc));
    let mut ticks: u64 = 0;
    loop {
        // the bank channel: at start, then every 5 minutes
        if ticks % 10 == 0 {
            if let Err(e) = sync_bank(&http, &db, qc).await {
                tracing::warn!("quiz: bank sync failed: {e:#}");
            }
        }
        ticks += 1;
        tokio::time::sleep(TICK).await;
        let now = ist_now();
        if now.time() < at {
            continue;
        }
        let today = now.date_naive().to_string();
        match db.meta_get(LAST_DAY).await {
            Ok(Some(d)) if d == today => continue,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("quiz: could not read {LAST_DAY}: {e:#}");
                continue;
            }
        }
        // mark first: a crash mid-cycle must not post the same day twice
        if let Err(e) = db.meta_set(LAST_DAY, &today).await {
            tracing::warn!("quiz: could not set {LAST_DAY}: {e:#}");
            continue;
        }
        if let Err(e) = sync_bank(&http, &db, qc).await {
            tracing::warn!("quiz: bank sync failed: {e:#}");
        }
        let report = run_cycle(&http, &db, qc, None).await;
        tracing::info!("quiz: daily cycle done: {}", report.join("; "));
        if qc.bank_channel_id != 0 {
            let text = format!("Daily run {today}: {}", report.join("; "));
            let _ = serenity::ChannelId::new(qc.bank_channel_id)
                .send_message(&http, serenity::CreateMessage::new().content(text))
                .await;
        }
    }
}

/// Mark today as done, so the timer doesn't run again after a manual post.
pub async fn mark_today(db: &Db) -> anyhow::Result<()> {
    db.meta_set(LAST_DAY, &ist_now().date_naive().to_string()).await
}

/// For each subject in order (or just `only`): reveal its open questions from
/// earlier days in their threads, then post today's question, `gap_secs` apart
/// (no new questions on the reveal-only day). Returns one line per subject.
pub async fn run_cycle(http: &serenity::Http, db: &Db, qc: &QuizConfig, only: Option<&str>) -> Vec<String> {
    let now = ist_now();
    let today = now.date_naive();
    let new = posts_new(qc, today);
    let date = today.to_string();
    let mut report = Vec::new();
    let mut posted_any = false;
    for subject in qc.subjects.iter().filter(|s| only.is_none_or(|o| o == s.as_str())) {
        let mut line = format!("{subject}:");
        match db.quiz_open(subject, &date).await {
            Ok(open) => {
                for q in open {
                    match reveal(http, db, &q).await {
                        Ok(()) => line.push_str(&format!(" revealed {}", get_s(&q, "date"))),
                        Err(e) => {
                            tracing::error!("quiz: reveal {} failed: {e:#}", get_s(&q, "qid"));
                            line.push_str(&format!(" reveal of {} failed", get_s(&q, "date")));
                        }
                    }
                }
            }
            Err(e) => tracing::error!("quiz: open questions for {subject}: {e:#}"),
        }
        if !new {
            line.push_str(" no new questions today");
            report.push(line);
            continue;
        }
        match db.quiz_unposted(&date, subject).await {
            Ok(Some(q)) => {
                if posted_any {
                    tokio::time::sleep(Duration::from_secs(qc.gap_secs)).await;
                }
                match post(http, db, qc, &q).await {
                    Ok(()) => {
                        line.push_str(" posted today's");
                        posted_any = true;
                    }
                    Err(e) => {
                        tracing::error!("quiz: post {} failed: {e:#}", get_s(&q, "qid"));
                        line.push_str(" post failed");
                    }
                }
            }
            Ok(None) => line.push_str(" nothing to post today"),
            Err(e) => tracing::error!("quiz: today's {subject} question: {e:#}"),
        }
        report.push(line);
    }
    report
}

async fn post(http: &serenity::Http, db: &Db, qc: &QuizConfig, q: &Row) -> anyhow::Result<()> {
    let channel = serenity::ChannelId::new(qc.channel_id);
    let qid = get_s(q, "qid");
    let mut text = question_text(q, &qc.post_time);
    let role = qc.roles.get(&get_s(q, "subject")).copied().unwrap_or(0);
    let mut msg = serenity::CreateMessage::new();
    if role != 0 {
        text = format!("<@&{role}>\n{text}");
        msg = msg.allowed_mentions(serenity::CreateAllowedMentions::new().roles(vec![serenity::RoleId::new(role)]));
    }
    let sent = channel.send_message(http, msg.content(text).components(buttons(q))).await?;
    let label = NaiveDate::parse_from_str(&get_s(q, "date"), "%Y-%m-%d").map(|d| d.format("%-d %b").to_string()).unwrap_or_default();
    let name = format!("{} {label} discussion", subject_name(&get_s(q, "subject")));
    let thread = match channel
        .create_thread_from_message(
            http,
            sent.id,
            serenity::CreateThread::new(name).auto_archive_duration(serenity::AutoArchiveDuration::OneDay),
        )
        .await
    {
        Ok(t) => Some(t.id.get()),
        Err(e) => {
            tracing::warn!("quiz: thread for {qid} failed: {e}");
            None
        }
    };
    db.quiz_record_post(&qid, qc.channel_id, sent.id.get(), thread).await
}

/// Answer and solution inside the question's thread (or as a reply when it has none).
async fn reveal(http: &serenity::Http, db: &Db, q: &Row) -> anyhow::Result<()> {
    let qid = get_s(q, "qid");
    if get_i(q, "ours") == 0 {
        match import_votes(db, q).await {
            Ok(_) => {
                db.query("UPDATE quiz_posts SET votes_done = 1 WHERE qid = ?", &[qid.as_str().into()]).await?;
            }
            Err(e) => tracing::warn!("quiz: poll votes for {qid}: {e:#}"),
        }
    }
    let Some(counts) = db.quiz_close(&qid).await? else { return Ok(()) };
    let channel = serenity::ChannelId::new(get_s(q, "channel_id").parse()?);
    let message = serenity::MessageId::new(get_s(q, "message_id").parse()?);
    let thread = get_s(q, "thread_id").parse::<u64>().ok().map(serenity::ChannelId::new);
    let split = if get_s(q, "kind") == "mcq" {
        match db.quiz_split(&qid).await {
            Ok(split) => Some(split),
            Err(e) => {
                tracing::warn!("quiz: answer split for {qid}: {e:#}");
                None
            }
        }
    } else {
        None
    };
    for part in split_message(&reveal_text(q, Some(counts), split)) {
        let in_thread = match thread {
            Some(t) => t.send_message(http, serenity::CreateMessage::new().content(part.clone())).await.is_ok(),
            None => false,
        };
        if !in_thread {
            let reply = serenity::CreateMessage::new().content(part).reference_message((channel, message));
            channel.send_message(http, reply).await?;
        }
    }
    // take the buttons off the bot's own question
    if get_i(q, "ours") == 1 {
        if let Err(e) = channel.edit_message(http, message, serenity::EditMessage::new().components(vec![])).await {
            tracing::warn!("quiz: could not remove buttons from {qid}: {e}");
        }
    }
    Ok(())
}

// ---------- answers ----------

const CLOSED: &str = "This question is closed. The answer is in its thread.";

pub async fn on_component(ctx: &serenity::Context, i: &serenity::ComponentInteraction, db: &Db) -> anyhow::Result<()> {
    let Some(rest) = i.data.custom_id.strip_prefix("dq:") else { return Ok(()) };
    let (qid, pick) = rest.rsplit_once(':').ok_or_else(|| anyhow!("bad custom id"))?;
    if pick == "n" {
        // the box must open at once (Discord allows 3 s); the closed check runs on submit
        let modal = serenity::CreateModal::new(format!("dqm:{qid}"), "Your answer").components(vec![
            serenity::CreateActionRow::InputText(
                serenity::CreateInputText::new(serenity::InputTextStyle::Short, "Answer (a number)", "answer")
                    .required(true)
                    .max_length(20),
            ),
        ]);
        i.create_response(&ctx.http, serenity::CreateInteractionResponse::Modal(modal)).await?;
        return Ok(());
    }
    let letter = pick.parse::<usize>().ok().and_then(|n| LETTERS.get(n)).ok_or_else(|| anyhow!("bad choice"))?;
    // acknowledge at once (Discord allows 3 s), then save and fill in the private reply
    i.defer_ephemeral(&ctx.http).await?;
    let text = record_or_sorry(db, qid, &i.user, letter).await;
    i.edit_response(&ctx.http, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

/// The student's private reply; a failure still tells them something.
async fn record_or_sorry(db: &Db, qid: &str, user: &serenity::User, answer: &str) -> String {
    match record(db, qid, user, answer).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!("quiz: saving {qid} for {}: {e:#}", user.id);
            "Sorry, your answer could not be saved. Please press the button again.".into()
        }
    }
}

pub async fn on_modal(ctx: &serenity::Context, m: &serenity::ModalInteraction, db: &Db) -> anyhow::Result<()> {
    let Some(qid) = m.data.custom_id.strip_prefix("dqm:") else { return Ok(()) };
    let value = m
        .data
        .components
        .iter()
        .flat_map(|row| row.components.iter())
        .find_map(|c| match c {
            serenity::ActionRowComponent::InputText(t) => t.value.clone(),
            _ => None,
        })
        .unwrap_or_default();
    let value = value.trim().replace(',', "");
    m.defer_ephemeral(&ctx.http).await?;
    let text = if value.parse::<f64>().is_err() {
        "That is not a number. Press Answer again and type only the number.".to_string()
    } else {
        record_or_sorry(db, qid, &m.user, &value).await
    };
    m.edit_response(&ctx.http, serenity::EditInteractionResponse::new().content(text)).await?;
    Ok(())
}

/// Store an answer if the question is still open; the text to show the student.
async fn record(db: &Db, qid: &str, user: &serenity::User, answer: &str) -> anyhow::Result<String> {
    match db.quiz_post_state(qid).await? {
        Some(0) => {}
        Some(_) => return Ok(CLOSED.into()),
        None => bail!("answer for unknown question {qid}"),
    }
    let Some(q) = db.quiz_question(qid).await? else { bail!("question {qid} not in the bank") };
    let correct = is_correct(&get_s(&q, "kind"), &get_s(&q, "key"), answer);
    Ok(match db.quiz_answer(qid, user.id.get(), &user.name, answer, correct).await? {
        None => format!("Saved: you chose **{answer}**. Only you can see this. The answer goes up in the thread at the next reveal."),
        Some(earlier) => format!("You already answered this one: **{earlier}**. One try each."),
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_line() {
        assert_eq!(stats_text(5, 12, None), "**5 of 12** got it right.");
        assert_eq!(
            stats_text(5, 12, Some([2, 5, 3, 2])),
            "**5 of 12** got it right.\nAnswers: A: 2 | B: 5 | C: 3 | D: 2"
        );
    }

    fn subjects() -> Vec<String> {
        QuizConfig::default().subjects
    }

    fn day(json: &str) -> DayFile {
        serde_json::from_str(json).unwrap()
    }

    const DAY: &str = r#"{"date": "12 Dec", "channel": "1", "gap_seconds": 120, "questions": [
        {"subject": "Physics", "type": "numerical", "key": "20", "post": "**Daily Question: Physics**\n\nFind x.\n\nReply in the thread with your answer in spoiler tags.", "reveal": "**Physics answer: 20**", "message_id": "111", "reveal_id": "112"},
        {"subject": "Maths", "type": "mcq", "key": "c", "post": "**Daily Question: Maths**\n\nPick one.\n\nA) 1\nB) 2\nC) 3\nD) 4\n\nVote in the poll. Answer + solution tomorrow.", "reveal": "**Maths answer: C**", "message_id": "121"},
        {"subject": "Biology", "type": "mcq", "key": "A", "post": "Q", "reveal": "R"}
    ]}"#;

    #[test]
    fn reads_day_files() {
        let items = day_items("days/2026-12-12.json", &day(DAY), &subjects()).unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].qid, "2026-12-12-physics");
        assert_eq!(items[0].kind, "numerical");
        assert_eq!(items[0].post, "**Daily Question: Physics**\n\nFind x.");
        assert_eq!(items[0].posted, Some((111, 111, true)));
        assert_eq!(items[1].key, "C");
        assert!(items[1].post.ends_with("D) 4"));
        assert_eq!(items[1].posted, Some((121, 121, false)));
        assert_eq!(items[2].posted, None);
    }

    #[test]
    fn rejects_bad_day_files() {
        assert!(day_items("12 Dec.json", &day(DAY), &subjects()).is_err());
        let bad = DAY.replace(r#""key": "c""#, r#""key": "E""#).replace(r#""subject": "Biology""#, r#""subject": "History""#);
        assert_eq!(day_items("2026-12-12.json", &day(&bad), &subjects()).unwrap_err().len(), 2);
    }

    #[test]
    fn checks_answers() {
        assert!(is_correct("mcq", "B", "b"));
        assert!(!is_correct("mcq", "B", "C"));
        assert!(is_correct("numerical", "12", " 12.0 "));
        assert!(is_correct("numerical", "2.5", "2.5"));
        assert!(!is_correct("numerical", "12", "13"));
        assert!(!is_correct("numerical", "12", "twelve"));
    }

    #[test]
    fn sunday_is_reveal_only() {
        let mut qc = QuizConfig::default();
        assert_eq!(reveal_only_day(&qc), Some(Weekday::Sun));
        let sat = NaiveDate::from_ymd_opt(2026, 12, 19).unwrap();
        let sun = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
        let mon = NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        assert!(posts_new(&qc, sat));
        assert!(!posts_new(&qc, sun));
        assert!(posts_new(&qc, mon));
        qc.reveal_only_weekday = String::new();
        assert!(posts_new(&qc, sun));
    }

    #[test]
    fn splits_long_messages() {
        let long = "line\n".repeat(700);
        let parts = split_message(&long);
        assert!(parts.len() >= 2);
        assert!(parts.iter().all(|p| p.chars().count() <= LIMIT));
        assert_eq!(split_message("short"), vec!["short".to_string()]);
    }

    #[test]
    fn parses_times() {
        assert_eq!(parse_hhmm("19:00"), NaiveTime::from_hms_opt(19, 0, 0));
        assert!(parse_hhmm("7pm").is_none());
    }
}
