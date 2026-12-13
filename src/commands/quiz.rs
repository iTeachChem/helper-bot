//! `+quiz`: staff commands for the daily quiz (see src/quiz.rs).

use poise::serenity_prelude as serenity;

use super::stats::is_mocks_staff;
use crate::quiz::{self, BankItem, DayFile};
use crate::{Context, Error};

const USAGE: &str = "usage: `+quiz status`, `+quiz load` (attach day files like 2026-12-15.json), \
`+quiz preview <YYYY-MM-DD>` (sent by DM), `+quiz post [subject]` (post now)";

/// daily quiz (staff): `+quiz status`, `+quiz load`, `+quiz preview <date>`, `+quiz post`
#[poise::command(prefix_command)]
pub async fn quiz(ctx: Context<'_>, #[rest] args: Option<String>) -> Result<(), Error> {
    if !is_mocks_staff(ctx).await {
        ctx.say("the quiz commands are for staff. Answer today's questions with their buttons.").await?;
        return Ok(());
    }
    let args = args.unwrap_or_default();
    let mut words = args.split_whitespace();
    match words.next().map(str::to_lowercase).as_deref() {
        Some("status") => status(ctx).await,
        Some("load") => load(ctx).await,
        Some("preview") => preview(ctx, words.next()).await,
        Some("post") => post_now(ctx, words.next().map(str::to_lowercase)).await,
        _ => {
            ctx.say(USAGE).await?;
            Ok(())
        }
    }
}

async fn status(ctx: Context<'_>) -> Result<(), Error> {
    let data = ctx.data();
    let qc = &data.config.quiz;
    let now = quiz::ist_now();
    let today = now.date_naive().to_string();
    let mut lines = vec![if qc.channel_id == 0 {
        "Daily quiz is **off**: set `[quiz] channel_id` in config.toml.".to_string()
    } else {
        format!(
            "Posts at **{} IST** in <#{}>, {} s apart; day off: {}.",
            qc.post_time,
            qc.channel_id,
            qc.gap_secs,
            quiz::skip_day(qc).map_or("none".to_string(), |d| d.to_string())
        )
    }];
    let last = data.db.meta_get("quiz_last_day").await.ok().flatten().unwrap_or_else(|| "never".into());
    lines.push(format!("Last daily run: {last}. Today: {today}."));
    match data.db.quiz_upcoming(&today).await {
        Ok(days) if !days.is_empty() => {
            let list: Vec<String> = days
                .iter()
                .map(|r| {
                    let date = r.get("date").map(|v| v.as_str().to_string()).unwrap_or_default();
                    let n = r.get("n").map_or(0, |v| v.as_i64());
                    format!("{date} ({n})")
                })
                .collect();
            lines.push(format!("Queued: {}", list.join(", ")));
        }
        Ok(_) => lines.push("Queued: **nothing**. Load the next day files.".into()),
        Err(e) => lines.push(format!("Queued: couldn't read ({e}).")),
    }
    for s in &qc.subjects {
        let open = data.db.quiz_open(s, "9999-12-31").await.map(|v| v.len()).unwrap_or(0);
        lines.push(format!("{s}: {open} waiting for the reveal"));
    }
    ctx.say(lines.join("\n")).await?;
    Ok(())
}

async fn load(ctx: Context<'_>) -> Result<(), Error> {
    let poise::Context::Prefix(p) = ctx else { return Ok(()) };
    let files: Vec<&serenity::Attachment> = p.msg.attachments.iter().filter(|a| a.filename.ends_with(".json")).collect();
    if files.is_empty() {
        ctx.say("attach the day files (like 2026-12-15.json) to the `+quiz load` message.").await?;
        return Ok(());
    }
    let subjects = &ctx.data().config.quiz.subjects;
    let mut items: Vec<BankItem> = Vec::new();
    let mut errs: Vec<String> = Vec::new();
    let mut dates: Vec<String> = Vec::new();
    for f in files {
        let bytes = f.download().await?;
        let file: DayFile = match serde_json::from_slice(&bytes) {
            Ok(d) => d,
            Err(e) => {
                errs.push(format!("{}: not a day file ({e})", f.filename));
                continue;
            }
        };
        match quiz::day_items(&f.filename, &file, subjects) {
            Ok(mut v) => {
                if let Some(q) = v.first() {
                    dates.push(q.date.clone());
                }
                items.append(&mut v);
            }
            Err(mut e) => errs.append(&mut e),
        }
    }
    if !errs.is_empty() {
        let shown: Vec<_> = errs.iter().take(15).cloned().collect();
        ctx.say(format!("Nothing loaded. {} problem(s):\n{}", errs.len(), shown.join("\n"))).await?;
        return Ok(());
    }
    ctx.data().db.quiz_upsert(&items, ctx.data().config.quiz.channel_id).await?;
    let already = items.iter().filter(|q| q.posted.is_some()).count();
    // the files hold the keys: take them out of the channel
    if let Err(e) = p.msg.delete(ctx.http()).await {
        tracing::warn!("quiz: could not delete the load message: {e}");
    }
    dates.sort();
    ctx.say(format!(
        "Loaded {} questions for {} ({} already posted by the PC runner, recorded so they are not posted again). \
         Your message was deleted so the keys stay hidden. `+quiz status` shows the queue.",
        items.len(),
        dates.join(", "),
        already
    ))
    .await?;
    Ok(())
}

async fn preview(ctx: Context<'_>, date: Option<&str>) -> Result<(), Error> {
    let Some(date) = date else {
        ctx.say("usage: `+quiz preview <YYYY-MM-DD>`").await?;
        return Ok(());
    };
    let rows = ctx.data().db.quiz_day(date).await?;
    if rows.is_empty() {
        ctx.say(format!("no questions for {date} in the bank.")).await?;
        return Ok(());
    }
    let qc = &ctx.data().config.quiz;
    let when = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .map(|d| quiz::next_post_label(d, quiz::skip_day(qc)))
        .unwrap_or_else(|_| "tomorrow".into());
    let mut sent_ok = true;
    for s in &qc.subjects {
        let Some(q) = rows.iter().find(|r| r.get("subject").map(|v| v.as_str()) == Some(s.as_str())) else { continue };
        let text = format!(
            "{}\n\n**Key: {}**\n\n{}",
            quiz::question_text(q, &when, &qc.post_time),
            q.get("key").map(|v| v.as_str()).unwrap_or(""),
            quiz::reveal_text(q, None)
        );
        for part in quiz::split_message(&text) {
            if ctx.author().direct_message(ctx.http(), serenity::CreateMessage::new().content(part)).await.is_err() {
                sent_ok = false;
            }
        }
    }
    ctx.say(if sent_ok { "sent to your DMs." } else { "couldn't DM you: allow DMs from server members." }).await?;
    Ok(())
}

async fn post_now(ctx: Context<'_>, only: Option<String>) -> Result<(), Error> {
    let data = ctx.data();
    if data.config.quiz.channel_id == 0 {
        ctx.say("set `[quiz] channel_id` in config.toml first.").await?;
        return Ok(());
    }
    if let Some(s) = &only {
        if !data.config.quiz.subjects.contains(s) {
            ctx.say(format!("unknown subject {s}.")).await?;
            return Ok(());
        }
    } else if let Err(e) = quiz::mark_today(&data.db).await {
        tracing::warn!("quiz: could not mark today: {e:#}");
    }
    ctx.say(match &only {
        Some(s) => format!("revealing open {s} questions and posting today's {s} question now."),
        None => "revealing open questions and posting today's now; the timed run is skipped for today.".into(),
    })
    .await?;
    let report = quiz::run_cycle(ctx.http(), &data.db, &data.config.quiz, only.as_deref()).await;
    ctx.say(format!("done: {}", report.join("; "))).await?;
    Ok(())
}
