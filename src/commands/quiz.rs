//! `+quiz`: staff commands for the daily quiz (see src/quiz.rs).

use poise::serenity_prelude as serenity;
use poise::CreateReply;

use super::stats::is_mocks_staff;
use crate::quiz::{self, BankItem};
use crate::{Context, Error};

const USAGE: &str = "usage: `+quiz status`, `+quiz load` (attach the bank .json), \
`+quiz preview <id>` (sent by DM), `+quiz post [subject]` (post now)";

/// daily quiz (staff): `+quiz status`, `+quiz load`, `+quiz preview <id>`, `+quiz post`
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
    let mut lines = vec![if qc.channel_id == 0 {
        "Daily quiz is **off**: set `[quiz] channel_id` in config.toml.".to_string()
    } else {
        format!("Posts daily at **{} IST** in <#{}>, {} s apart.", qc.post_time, qc.channel_id, qc.gap_secs)
    }];
    let last = data.db.meta_get("quiz_last_day").await.ok().flatten().unwrap_or_else(|| "never".into());
    lines.push(format!("Last daily run: {last}."));
    for s in &qc.subjects {
        let queued = data.db.quiz_queued(s).await.unwrap_or(-1);
        let open = data.db.quiz_open(s).await.map(|v| v.len()).unwrap_or(0);
        let next = match data.db.quiz_next(s).await {
            Ok(Some(r)) => r.get("qid").map(|v| v.as_str().to_string()).unwrap_or_default(),
            _ => "none".into(),
        };
        let warn = if queued < 3 { " (running low)" } else { "" };
        lines.push(format!("{s}: {queued} queued{warn}, {open} open, next {next}"));
    }
    ctx.say(lines.join("\n")).await?;
    Ok(())
}

async fn load(ctx: Context<'_>) -> Result<(), Error> {
    let poise::Context::Prefix(p) = ctx else { return Ok(()) };
    let files: Vec<&serenity::Attachment> = p.msg.attachments.iter().filter(|a| a.filename.ends_with(".json")).collect();
    if files.is_empty() {
        ctx.say("attach the question bank as a .json file to the `+quiz load` message.").await?;
        return Ok(());
    }
    let mut items: Vec<BankItem> = Vec::new();
    for f in files {
        let bytes = f.download().await?;
        match serde_json::from_slice::<Vec<BankItem>>(&bytes) {
            Ok(mut v) => items.append(&mut v),
            Err(e) => {
                ctx.say(format!("{}: not a question bank ({e}).", f.filename)).await?;
                return Ok(());
            }
        }
    }
    let errs = quiz::validate(&items, &ctx.data().config.quiz.subjects);
    if !errs.is_empty() {
        let shown: Vec<_> = errs.iter().take(15).cloned().collect();
        ctx.say(format!("Nothing loaded. {} problem(s):\n{}", errs.len(), shown.join("\n"))).await?;
        return Ok(());
    }
    ctx.data().db.quiz_upsert(&items).await?;
    let mut by: std::collections::BTreeMap<&str, usize> = Default::default();
    for q in &items {
        *by.entry(q.subject.as_str()).or_default() += 1;
    }
    let counts: Vec<String> = by.iter().map(|(s, n)| format!("{s} {n}")).collect();
    // the file holds the keys: take it out of the channel
    if let Err(e) = p.msg.delete(ctx.http()).await {
        tracing::warn!("quiz: could not delete the load message: {e}");
    }
    ctx.say(format!(
        "Loaded {} questions ({}). Your message with the file was deleted so the keys stay hidden. `+quiz status` shows the queue.",
        items.len(),
        counts.join(", ")
    ))
    .await?;
    Ok(())
}

async fn preview(ctx: Context<'_>, qid: Option<&str>) -> Result<(), Error> {
    let Some(qid) = qid else {
        ctx.say("usage: `+quiz preview <id>`").await?;
        return Ok(());
    };
    let Some(q) = ctx.data().db.quiz_question(qid).await? else {
        ctx.say(format!("no question {qid} in the bank.")).await?;
        return Ok(());
    };
    let date = quiz::ist_now().format("%-d %b").to_string();
    let (qe, qimg, _) = quiz::question_parts(&q, &date, false);
    let (ae, aimg) = quiz::reveal_parts(&q, None);
    let mut msg = serenity::CreateMessage::new().embed(qe).embed(ae);
    for img in [qimg, aimg].into_iter().flatten() {
        msg = msg.add_file(img);
    }
    match ctx.author().direct_message(ctx.http(), msg).await {
        Ok(_) => ctx.say("sent to your DMs.").await?,
        Err(_) => ctx.say("couldn't DM you: allow DMs from server members.").await?,
    };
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
    ctx.send(CreateReply::default().content(match &only {
        Some(s) => format!("posting {s} now (reveal of the open one first)."),
        None => "posting today's questions now; the 7 pm run is skipped for today.".into(),
    }))
    .await?;
    let report = quiz::run_cycle(ctx.http(), &data.db, &data.config.quiz, only.as_deref()).await;
    ctx.say(format!("done: {}", report.join("; "))).await?;
    Ok(())
}
