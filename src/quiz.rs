//! Daily quiz: one question per subject every day, posted in one channel a few
//! minutes apart, each with its own answer buttons and discussion thread. The
//! next day the bot posts the answer and solution, credits `+lb quiz`, and
//! posts the new questions.
//!
//! Questions and keys live only in Turso (`quiz_bank`), loaded by staff with
//! `+quiz load` and a JSON file, because this repo is public.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail};
use base64::Engine as _;
use chrono::{DateTime, FixedOffset, NaiveTime, Utc};
use poise::serenity_prelude as serenity;
use serde::Deserialize;

use crate::config::{Config, QuizConfig};
use crate::db::{Db, Row, Value};

const LETTERS: [&str; 4] = ["A", "B", "C", "D"];
const TICK: Duration = Duration::from_secs(30);

// ---------- bank file ----------

#[derive(Debug, Clone, Deserialize)]
pub struct Link {
    pub label: String,
    pub url: String,
}

/// One question in a `+quiz load` file.
#[derive(Debug, Clone, Deserialize)]
pub struct BankItem {
    pub id: String,
    pub subject: String,
    /// order within its subject: the lowest unposted seq goes out next
    pub seq: i64,
    /// "mcq" or "numeric"
    #[serde(rename = "type")]
    pub kind: String,
    pub stem: String,
    #[serde(default)]
    pub choices: Vec<String>,
    /// mcq: index 0-3 of the right choice
    #[serde(default)]
    pub correct: Option<i64>,
    /// numeric: the answer as a number
    #[serde(default)]
    pub answer: Option<f64>,
    pub solution: String,
    #[serde(default)]
    pub chapter: String,
    #[serde(default)]
    pub khan: Option<Link>,
    #[serde(default)]
    pub video: Option<Link>,
    /// question figure, PNG as base64
    #[serde(default)]
    pub image: Option<String>,
    /// solution figure, PNG as base64
    #[serde(default)]
    pub solution_image: Option<String>,
}

/// Problems that stop a file from loading. Empty means it is fine.
pub fn validate(items: &[BankItem], subjects: &[String]) -> Vec<String> {
    let mut errs = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for q in items {
        let id = &q.id;
        if id.is_empty() || id.len() > 40 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            errs.push(format!("{id}: id must be 1-40 letters, digits, - or _"));
        }
        if !seen.insert(id.clone()) {
            errs.push(format!("{id}: id appears twice"));
        }
        if !subjects.iter().any(|s| s == &q.subject) {
            errs.push(format!("{id}: subject '{}' is not in [quiz] subjects", q.subject));
        }
        if q.stem.trim().is_empty() || q.solution.trim().is_empty() {
            errs.push(format!("{id}: empty stem or solution"));
        }
        if q.stem.len() + q.choices.iter().map(|c| c.len() + 8).sum::<usize>() > 3800 {
            errs.push(format!("{id}: stem and choices are too long for one embed"));
        }
        if q.solution.len() > 3000 {
            errs.push(format!("{id}: solution is over 3000 characters"));
        }
        match q.kind.as_str() {
            "mcq" => {
                if q.choices.len() != 4 {
                    errs.push(format!("{id}: an mcq needs 4 choices"));
                }
                if !matches!(q.correct, Some(0..=3)) {
                    errs.push(format!("{id}: an mcq needs correct 0-3"));
                }
            }
            "numeric" => {
                if q.answer.is_none() {
                    errs.push(format!("{id}: a numeric question needs answer"));
                }
            }
            other => errs.push(format!("{id}: type '{other}' must be mcq or numeric")),
        }
        for (name, img) in [("image", &q.image), ("solution_image", &q.solution_image)] {
            if let Some(b64) = img {
                match base64::engine::general_purpose::STANDARD.decode(b64) {
                    Ok(bytes) if bytes.starts_with(b"\x89PNG") => {}
                    _ => errs.push(format!("{id}: {name} is not a base64 PNG")),
                }
            }
        }
        for link in [&q.khan, &q.video].into_iter().flatten() {
            if !link.url.starts_with("https://") {
                errs.push(format!("{id}: link '{}' must start with https://", link.url));
            }
        }
    }
    errs
}

// ---------- helpers ----------

pub fn ist() -> FixedOffset {
    FixedOffset::east_opt(5 * 3600 + 1800).unwrap()
}

pub fn ist_now() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&ist())
}

pub fn parse_hhmm(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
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

fn subject_colour(s: &str) -> u32 {
    match s {
        "physics" => 0x3B7DD8,
        "chemistry" => 0x2E9E6A,
        "maths" => 0xC9822B,
        "biology" => 0x9C5BC9,
        _ => 0x808080,
    }
}

/// Bank text is plain: keep Discord from reading * _ ~ | ` as formatting.
pub fn escape_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '_' | '~' | '|' | '`' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn get_s(r: &Row, k: &str) -> String {
    r.get(k).map(|v| v.as_str().to_string()).unwrap_or_default()
}

fn get_opt(r: &Row, k: &str) -> Option<String> {
    r.get(k).map(|v| v.as_str().to_string()).filter(|s| !s.is_empty())
}

fn get_i(r: &Row, k: &str) -> i64 {
    r.get(k).map_or(0, |v| v.as_i64())
}

fn choices(r: &Row) -> Vec<String> {
    serde_json::from_str(&get_s(r, "choices")).unwrap_or_default()
}

/// Numeric answers match within a small tolerance; mcq answers are the letter.
pub fn is_correct(q: &Row, given: &str) -> bool {
    match get_s(q, "kind").as_str() {
        "mcq" => LETTERS.get(get_i(q, "correct") as usize).is_some_and(|l| l.eq_ignore_ascii_case(given.trim())),
        _ => {
            let key: Option<f64> = get_s(q, "answer").parse().ok();
            let got: Option<f64> = given.trim().replace(',', "").parse().ok();
            match (key, got) {
                (Some(k), Some(g)) => (k - g).abs() <= 1e-6_f64.max(k.abs() * 1e-9),
                _ => false,
            }
        }
    }
}

fn key_text(q: &Row) -> String {
    if get_s(q, "kind") == "mcq" {
        let i = get_i(q, "correct") as usize;
        let letter = LETTERS.get(i).copied().unwrap_or("?");
        let text = choices(q).get(i).cloned().unwrap_or_default();
        if text.is_empty() || text == letter {
            letter.to_string()
        } else {
            format!("{letter}. {}", escape_md(&text))
        }
    } else {
        let a = get_s(q, "answer");
        a.strip_suffix(".0").map(str::to_string).unwrap_or(a)
    }
}

fn png(b64: Option<String>, name: &str) -> Option<serenity::CreateAttachment> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64?).ok()?;
    Some(serenity::CreateAttachment::bytes(bytes, name.to_string()))
}

// ---------- messages ----------

/// The question embed, its figure and (when `buttons`) its answer buttons.
pub fn question_parts(
    q: &Row,
    date_label: &str,
    buttons: bool,
) -> (serenity::CreateEmbed, Option<serenity::CreateAttachment>, Vec<serenity::CreateActionRow>) {
    let subject = get_s(q, "subject");
    let qid = get_s(q, "qid");
    let mcq = get_s(q, "kind") == "mcq";
    let mut desc = escape_md(&get_s(q, "stem"));
    if mcq {
        let ch = choices(q);
        // option text equal to its letter means the options are in the figure
        if ch.iter().enumerate().any(|(i, c)| c != LETTERS[i]) {
            desc.push('\n');
            for (i, c) in ch.iter().enumerate() {
                desc.push_str(&format!("\n**{}.** {}", LETTERS[i], escape_md(c)));
            }
        }
    }
    let footer = if mcq {
        "Pick A, B, C or D below. One try each. Answer and solution come with tomorrow's questions."
    } else {
        "Press Answer and type a number. One try each. Answer and solution come with tomorrow's questions."
    };
    let mut embed = serenity::CreateEmbed::new()
        .title(format!("{}: daily question, {date_label}", subject_name(&subject)))
        .description(desc)
        .colour(subject_colour(&subject))
        .footer(serenity::CreateEmbedFooter::new(footer));
    let image = png(get_opt(q, "image"), "question.png");
    if image.is_some() {
        embed = embed.image("attachment://question.png");
    }
    let mut rows = Vec::new();
    if buttons {
        let btns: Vec<serenity::CreateButton> = if mcq {
            LETTERS
                .iter()
                .enumerate()
                .map(|(i, l)| {
                    serenity::CreateButton::new(format!("dq:{qid}:{i}")).label(*l).style(serenity::ButtonStyle::Secondary)
                })
                .collect()
        } else {
            vec![serenity::CreateButton::new(format!("dq:{qid}:n")).label("Answer").style(serenity::ButtonStyle::Primary)]
        };
        rows.push(serenity::CreateActionRow::Buttons(btns));
    }
    (embed, image, rows)
}

/// The answer embed for the reveal (also used by `+quiz preview`).
pub fn reveal_parts(q: &Row, counts: Option<(i64, i64)>) -> (serenity::CreateEmbed, Option<serenity::CreateAttachment>) {
    let subject = get_s(q, "subject");
    let mut desc = format!("**Answer: {}**\n\n{}", key_text(q), escape_md(&get_s(q, "solution")));
    if let Some((right, total)) = counts {
        desc.push_str(&format!("\n\n**{right} of {total}** got it right."));
    }
    let mut links = Vec::new();
    if let (Some(l), Some(u)) = (get_opt(q, "khan_label"), get_opt(q, "khan_url")) {
        links.push(format!("Practice: [{}]({u})", escape_md(&l)));
    }
    if let (Some(l), Some(u)) = (get_opt(q, "video_label"), get_opt(q, "video_url")) {
        links.push(format!("Video: [{}]({u})", escape_md(&l)));
    }
    if !links.is_empty() {
        desc.push_str("\n\n");
        desc.push_str(&links.join("\n"));
    }
    let mut embed = serenity::CreateEmbed::new()
        .title(format!("{}: answer", subject_name(&subject)))
        .description(desc)
        .colour(subject_colour(&subject));
    let image = png(get_opt(q, "solution_image"), "solution.png");
    if image.is_some() {
        embed = embed.image("attachment://solution.png");
    }
    (embed, image)
}

// ---------- database ----------

pub const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS quiz_bank (
        qid            TEXT    PRIMARY KEY,
        subject        TEXT    NOT NULL,
        seq            INTEGER NOT NULL,
        kind           TEXT    NOT NULL,
        stem           TEXT    NOT NULL,
        choices        TEXT    NOT NULL DEFAULT '[]',
        correct        INTEGER,
        answer         TEXT,
        solution       TEXT    NOT NULL,
        chapter        TEXT,
        khan_label     TEXT,
        khan_url       TEXT,
        video_label    TEXT,
        video_url      TEXT,
        image          TEXT,
        solution_image TEXT,
        loaded_at      TEXT
    )",
    "CREATE INDEX IF NOT EXISTS idx_quiz_bank_subject ON quiz_bank (subject, seq)",
    "CREATE TABLE IF NOT EXISTS quiz_posts (
        qid        TEXT    PRIMARY KEY,
        channel_id TEXT    NOT NULL,
        message_id TEXT    NOT NULL,
        thread_id  TEXT,
        posted_at  TEXT    NOT NULL,
        revealed   INTEGER NOT NULL DEFAULT 0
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
    pub async fn quiz_upsert(&self, items: &[BankItem]) -> anyhow::Result<()> {
        let loaded = now_str();
        for chunk in items.chunks(10) {
            let stmts = chunk
                .iter()
                .map(|q| {
                    let args: Vec<Value> = vec![
                        q.id.as_str().into(),
                        q.subject.as_str().into(),
                        q.seq.into(),
                        q.kind.as_str().into(),
                        q.stem.as_str().into(),
                        serde_json::to_string(&q.choices).unwrap_or_else(|_| "[]".into()).into(),
                        q.correct.map_or(Value::Null, Value::Int),
                        q.answer.map_or(Value::Null, |a| Value::Text(a.to_string())),
                        q.solution.as_str().into(),
                        q.chapter.as_str().into(),
                        q.khan.as_ref().map_or(Value::Null, |l| l.label.as_str().into()),
                        q.khan.as_ref().map_or(Value::Null, |l| l.url.as_str().into()),
                        q.video.as_ref().map_or(Value::Null, |l| l.label.as_str().into()),
                        q.video.as_ref().map_or(Value::Null, |l| l.url.as_str().into()),
                        q.image.as_deref().map_or(Value::Null, Value::from),
                        q.solution_image.as_deref().map_or(Value::Null, Value::from),
                        loaded.as_str().into(),
                    ];
                    Db::stmt(
                        "INSERT INTO quiz_bank (qid, subject, seq, kind, stem, choices, correct, answer, solution,
                             chapter, khan_label, khan_url, video_label, video_url, image, solution_image, loaded_at)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                         ON CONFLICT (qid) DO UPDATE SET
                             subject = excluded.subject, seq = excluded.seq, kind = excluded.kind,
                             stem = excluded.stem, choices = excluded.choices, correct = excluded.correct,
                             answer = excluded.answer, solution = excluded.solution, chapter = excluded.chapter,
                             khan_label = excluded.khan_label, khan_url = excluded.khan_url,
                             video_label = excluded.video_label, video_url = excluded.video_url,
                             image = excluded.image, solution_image = excluded.solution_image,
                             loaded_at = excluded.loaded_at",
                        &args,
                    )
                })
                .collect();
            self.run_stmts(stmts).await?;
        }
        Ok(())
    }

    pub async fn quiz_question(&self, qid: &str) -> anyhow::Result<Option<Row>> {
        Ok(self.query("SELECT * FROM quiz_bank WHERE qid = ?", &[qid.into()]).await?.into_iter().next())
    }

    /// The lowest-seq question of a subject that has not been posted.
    pub async fn quiz_next(&self, subject: &str) -> anyhow::Result<Option<Row>> {
        Ok(self
            .query(
                "SELECT * FROM quiz_bank b WHERE subject = ?
                 AND NOT EXISTS (SELECT 1 FROM quiz_posts p WHERE p.qid = b.qid)
                 ORDER BY seq, qid LIMIT 1",
                &[subject.into()],
            )
            .await?
            .into_iter()
            .next())
    }

    pub async fn quiz_queued(&self, subject: &str) -> anyhow::Result<i64> {
        let rows = self
            .query(
                "SELECT COUNT(*) AS n FROM quiz_bank b WHERE subject = ?
                 AND NOT EXISTS (SELECT 1 FROM quiz_posts p WHERE p.qid = b.qid)",
                &[subject.into()],
            )
            .await?;
        Ok(rows.first().map_or(0, |r| get_i(r, "n")))
    }

    /// Posted, not yet revealed questions of a subject, with their bank rows.
    pub async fn quiz_open(&self, subject: &str) -> anyhow::Result<Vec<Row>> {
        self.query(
            "SELECT b.*, p.channel_id, p.message_id, p.thread_id, p.revealed FROM quiz_posts p
             JOIN quiz_bank b ON b.qid = p.qid WHERE b.subject = ? AND p.revealed = 0 ORDER BY p.posted_at",
            &[subject.into()],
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
        let rows = self
            .query("SELECT COUNT(*) AS n, COALESCE(SUM(correct), 0) AS c FROM quiz_answers WHERE qid = ?", &[qid.into()])
            .await?;
        let r = rows.first();
        Ok(Some((r.map_or(0, |r| get_i(r, "c")), r.map_or(0, |r| get_i(r, "n")))))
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

// ---------- posting ----------

const LAST_DAY: &str = "quiz_last_day";

/// Checks every 30 s; at `post_time` (IST) runs the day's cycle once.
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
    tracing::info!("quiz: daily at {} IST in channel {}", qc.post_time, qc.channel_id);
    loop {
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
        let report = run_cycle(&http, &db, qc, None).await;
        tracing::info!("quiz: daily cycle done: {}", report.join("; "));
    }
}

/// Mark today as done, so the timer doesn't post again after a manual post.
pub async fn mark_today(db: &Db) -> anyhow::Result<()> {
    db.meta_set(LAST_DAY, &ist_now().date_naive().to_string()).await
}

/// For each subject in order (or just `only`): reveal its open question, then
/// post its next one, `gap_secs` apart. Returns one line per subject.
pub async fn run_cycle(http: &serenity::Http, db: &Db, qc: &QuizConfig, only: Option<&str>) -> Vec<String> {
    let mut report = Vec::new();
    let mut first = true;
    let date_label = ist_now().format("%-d %b").to_string();
    for subject in qc.subjects.iter().filter(|s| only.is_none_or(|o| o == s.as_str())) {
        if !first {
            tokio::time::sleep(Duration::from_secs(qc.gap_secs)).await;
        }
        let mut line = format!("{subject}:");
        match db.quiz_open(subject).await {
            Ok(open) => {
                for q in open {
                    match reveal(http, db, &q).await {
                        Ok(()) => line.push_str(&format!(" revealed {}", get_s(&q, "qid"))),
                        Err(e) => {
                            tracing::error!("quiz: reveal {} failed: {e:#}", get_s(&q, "qid"));
                            line.push_str(&format!(" reveal of {} failed", get_s(&q, "qid")));
                        }
                    }
                }
            }
            Err(e) => tracing::error!("quiz: open questions for {subject}: {e:#}"),
        }
        match db.quiz_next(subject).await {
            Ok(Some(q)) => match post(http, db, qc, &q, &date_label, first).await {
                Ok(()) => {
                    line.push_str(&format!(" posted {}", get_s(&q, "qid")));
                    first = false;
                }
                Err(e) => {
                    tracing::error!("quiz: post {} failed: {e:#}", get_s(&q, "qid"));
                    line.push_str(&format!(" post of {} failed", get_s(&q, "qid")));
                }
            },
            Ok(None) => {
                tracing::warn!("quiz: no {subject} question left in the bank");
                line.push_str(" bank empty");
            }
            Err(e) => tracing::error!("quiz: next {subject} question: {e:#}"),
        }
        report.push(line);
    }
    report
}

async fn post(http: &serenity::Http, db: &Db, qc: &QuizConfig, q: &Row, date_label: &str, ping: bool) -> anyhow::Result<()> {
    let channel = serenity::ChannelId::new(qc.channel_id);
    let qid = get_s(q, "qid");
    let (embed, image, rows) = question_parts(q, date_label, true);
    let mut msg = serenity::CreateMessage::new().embed(embed).components(rows);
    if let Some(img) = image {
        msg = msg.add_file(img);
    }
    if ping && qc.role_id != 0 {
        msg = msg
            .content(format!("<@&{}> today's questions are here.", qc.role_id))
            .allowed_mentions(serenity::CreateAllowedMentions::new().roles(vec![serenity::RoleId::new(qc.role_id)]));
    }
    let sent = channel.send_message(http, msg).await?;
    let name = format!("{} {date_label}: discuss here", subject_name(&get_s(q, "subject")));
    let thread = match channel
        .create_thread_from_message(
            http,
            sent.id,
            serenity::CreateThread::new(name).auto_archive_duration(serenity::AutoArchiveDuration::ThreeDays),
        )
        .await
    {
        Ok(t) => {
            let _ = t
                .id
                .send_message(http, serenity::CreateMessage::new().content("Discuss here. Please keep the answer hidden until the reveal (use spoilers: ||like this||)."))
                .await;
            Some(t.id.get())
        }
        Err(e) => {
            tracing::warn!("quiz: thread for {qid} failed: {e}");
            None
        }
    };
    db.quiz_record_post(&qid, qc.channel_id, sent.id.get(), thread).await
}

async fn reveal(http: &serenity::Http, db: &Db, q: &Row) -> anyhow::Result<()> {
    let qid = get_s(q, "qid");
    let Some(counts) = db.quiz_close(&qid).await? else { return Ok(()) };
    let channel = serenity::ChannelId::new(get_s(q, "channel_id").parse()?);
    let message = serenity::MessageId::new(get_s(q, "message_id").parse()?);
    let (embed, image) = reveal_parts(q, Some(counts));
    let mut msg = serenity::CreateMessage::new().embed(embed).reference_message((channel, message));
    if let Some(img) = image {
        msg = msg.add_file(img);
    }
    channel.send_message(http, msg).await?;
    // take the buttons off the question
    if let Err(e) = channel.edit_message(http, message, serenity::EditMessage::new().components(vec![])).await {
        tracing::warn!("quiz: could not remove buttons from {qid}: {e}");
    }
    Ok(())
}

// ---------- answers ----------

pub async fn on_component(ctx: &serenity::Context, i: &serenity::ComponentInteraction, db: &Db) -> anyhow::Result<()> {
    let Some(rest) = i.data.custom_id.strip_prefix("dq:") else { return Ok(()) };
    let (qid, pick) = rest.rsplit_once(':').ok_or_else(|| anyhow!("bad custom id"))?;
    if pick == "n" {
        if !open_or_say(ctx, i, db, qid).await? {
            return Ok(());
        }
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
    let text = record(db, qid, &i.user, letter).await?;
    reply(ctx, i.id, &i.token, &text).await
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
    let text = if value.parse::<f64>().is_err() {
        format!("'{}' is not a number. Press Answer again and type only the number.", escape_md(&value))
    } else {
        record(db, qid, &m.user, &value).await?
    };
    reply(ctx, m.id, &m.token, &text).await
}

/// Store an answer if the question is still open; the text to show the student.
async fn record(db: &Db, qid: &str, user: &serenity::User, answer: &str) -> anyhow::Result<String> {
    match db.quiz_post_state(qid).await? {
        Some(0) => {}
        Some(_) => return Ok("This question is closed. The answer is posted under it.".into()),
        None => bail!("answer for unknown question {qid}"),
    }
    let Some(q) = db.quiz_question(qid).await? else { bail!("question {qid} not in the bank") };
    let correct = is_correct(&q, answer);
    Ok(match db.quiz_answer(qid, user.id.get(), &user.name, answer, correct).await? {
        None => format!("Saved: you chose **{answer}**. Only you can see this. The answer comes with tomorrow's questions."),
        Some(earlier) => format!("You already answered this one: **{earlier}**. One try each."),
    })
}

async fn open_or_say(ctx: &serenity::Context, i: &serenity::ComponentInteraction, db: &Db, qid: &str) -> anyhow::Result<bool> {
    if db.quiz_post_state(qid).await? == Some(0) {
        return Ok(true);
    }
    reply(ctx, i.id, &i.token, "This question is closed. The answer is posted under it.").await?;
    Ok(false)
}

async fn reply(ctx: &serenity::Context, id: serenity::InteractionId, token: &str, text: &str) -> anyhow::Result<()> {
    let resp = serenity::CreateInteractionResponse::Message(
        serenity::CreateInteractionResponseMessage::new().content(text).ephemeral(true),
    );
    ctx.http.create_interaction_response(id, token, &resp, vec![]).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(kind: &str) -> BankItem {
        BankItem {
            id: "DQ-PHY-001".into(),
            subject: "physics".into(),
            seq: 1,
            kind: kind.into(),
            stem: "A ball is thrown up at 20 m/s. Find the time to the top (g = 10 m/s²).".into(),
            choices: vec!["1 s".into(), "2 s".into(), "3 s".into(), "4 s".into()],
            correct: Some(1),
            answer: Some(2.0),
            solution: "v = u − gt gives t = 20/10 = 2 s.".into(),
            chapter: "Kinematics".into(),
            khan: Some(Link { label: "Class 11 Physics: Motion".into(), url: "https://www.khanacademy.org/x".into() }),
            video: None,
            image: None,
            solution_image: None,
        }
    }

    fn subjects() -> Vec<String> {
        QuizConfig::default().subjects
    }

    #[test]
    fn validates_items() {
        assert!(validate(&[item("mcq")], &subjects()).is_empty());
        let mut bad = item("mcq");
        bad.choices.pop();
        bad.correct = Some(4);
        bad.subject = "history".into();
        assert_eq!(validate(&[bad], &subjects()).len(), 3);
        let mut img = item("numeric");
        img.image = Some("bm90IGEgcG5n".into());
        assert_eq!(validate(&[img], &subjects()).len(), 1);
        assert_eq!(validate(&[item("mcq"), item("mcq")], &subjects()).len(), 1);
    }

    fn row(kind: &str, correct: i64, answer: &str) -> Row {
        let mut r = Row::new();
        r.insert("kind".into(), Value::Text(kind.into()));
        r.insert("correct".into(), Value::Int(correct));
        r.insert("answer".into(), Value::Text(answer.into()));
        r.insert("choices".into(), Value::Text(json!(["1 s", "2 s", "3 s", "4 s"]).to_string()));
        r
    }

    #[test]
    fn checks_answers() {
        let mcq = row("mcq", 1, "");
        assert!(is_correct(&mcq, "B"));
        assert!(is_correct(&mcq, "b"));
        assert!(!is_correct(&mcq, "C"));
        let num = row("numeric", 0, "12");
        assert!(is_correct(&num, "12"));
        assert!(is_correct(&num, " 12.0 "));
        assert!(!is_correct(&num, "13"));
        assert!(!is_correct(&num, "twelve"));
        assert_eq!(key_text(&mcq), "B. 2 s");
        assert_eq!(key_text(&row("numeric", 0, "12")), "12");
    }

    #[test]
    fn escapes_markdown() {
        assert_eq!(escape_md("a*b_c"), "a\\*b\\_c");
    }

    #[test]
    fn parses_times() {
        assert_eq!(parse_hhmm("19:00"), NaiveTime::from_hms_opt(19, 0, 0));
        assert!(parse_hhmm("7pm").is_none());
    }
}
