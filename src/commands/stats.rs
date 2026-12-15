use std::time::Duration;

use poise::serenity_prelude as serenity;
use poise::CreateReply;

use super::{check_cooldown, parse_member};
use crate::render::{lb as lb_card, stats::StatsCard};
use crate::{Context, Error};

const COOLDOWN: Duration = Duration::from_secs(10);

fn fmt_time(secs: f64) -> String {
    let h = (secs / 3600.0).floor() as i64;
    let m = ((secs % 3600.0) / 60.0).floor() as i64;
    let s = secs % 60.0;
    if h != 0 {
        format!("{h}h {m}m")
    } else if m != 0 {
        format!("{m}m {s:.0}s")
    } else {
        format!("{s:.2}s")
    }
}

async fn fetch_avatar(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    match http.get(url).send().await {
        Ok(r) if r.status().is_success() => r.bytes().await.ok().map(|b| b.to_vec()),
        Ok(_) => None,
        Err(e) => {
            tracing::warn!("avatar fetch failed: {e}");
            None
        }
    }
}

fn leaderboard_button(ctx: Context<'_>) -> serenity::CreateActionRow {
    serenity::CreateActionRow::Buttons(vec![
        serenity::CreateButton::new_link(&ctx.data().config.urls.site_url).label("View Full Leaderboard"),
    ])
}

/// show quiz & doubt stats for you or another member
#[poise::command(prefix_command)]
pub async fn stats(ctx: Context<'_>, #[rest] who: Option<String>) -> Result<(), Error> {
    let target = match who.as_deref().and_then(|s| s.split_whitespace().next()) {
        Some(token) => match parse_member(ctx, token).await {
            Some(m) => m,
            None => {
                ctx.say("couldn't find that user.").await?;
                return Ok(());
            }
        },
        None => match ctx.author_member().await {
            Some(m) => m.into_owned(),
            None => return Ok(()),
        },
    };
    if !check_cooldown(ctx, "stats", COOLDOWN).await {
        return Ok(());
    }

    let row = match ctx.data().db.get_user_with_ranks(target.user.id.get()).await {
        Ok(row) => row,
        Err(e) => {
            tracing::error!("stats db error {}: {e}", target.user.id);
            ctx.say("couldn't fetch stats right now, try again later.").await?;
            return Ok(());
        }
    };
    let Some(row) = row else {
        ctx.say(format!("no stats found for **{}**.", target.display_name())).await?;
        return Ok(());
    };

    let get = |k: &str| row.get(k).cloned().unwrap_or(crate::db::Value::Null);
    let attempted = get("questions_attempted").as_i64();
    let solved = get("questions_solved").as_i64();
    let skipped = get("questions_skipped").as_i64();
    let points = get("points").as_f64() as i64;
    let total_secs = get("total_time_taken").as_f64();
    let rank = |k: &str| match get(k) {
        crate::db::Value::Null => "n/a".to_string(),
        v => format!("#{}", v.as_i64()),
    };
    let per_attempt = |v: f64| if attempted > 0 { v / attempted as f64 } else { 0.0 };

    let server_name = ctx.guild().map(|g| g.name.clone()).unwrap_or_else(|| "Direct Message".into());
    let card = StatsCard {
        username: target.display_name().to_string(),
        server_name,
        quiz_rank: rank("quiz_rank"),
        doubts_rank: rank("doubts_rank"),
        attempted,
        solved,
        skipped,
        points: (points != 0).then_some(points),
        total_time_str: (total_secs != 0.0).then(|| fmt_time(total_secs)),
        doubts_solved: get("doubts_solved").as_i64(),
        accuracy: per_attempt(solved as f64) * 100.0,
        avg_time: per_attempt(total_secs),
    };

    let _typing = ctx.channel_id().start_typing(&ctx.serenity_context().http);
    let avatar_url = target.face().replace("size=1024", "size=256");
    let avatar = fetch_avatar(&ctx.data().http, &avatar_url).await;
    let png = match render_blocking(move || crate::render::stats::render(avatar.as_deref(), &card)).await {
        Ok(png) => png,
        Err(e) => {
            tracing::error!("stats render error {}: {e}", target.user.id);
            ctx.say("couldn't generate stats card, try again later.").await?;
            return Ok(());
        }
    };

    ctx.send(
        CreateReply::default()
            .attachment(serenity::CreateAttachment::bytes(png, "stats.png"))
            .components(vec![leaderboard_button(ctx)]),
    )
    .await?;
    Ok(())
}

/// Run a card renderer off the async runtime, folding a panicked task into the error.
async fn render_blocking<F>(render: F) -> anyhow::Result<Vec<u8>>
where
    F: FnOnce() -> anyhow::Result<Vec<u8>> + Send + 'static,
{
    tokio::task::spawn_blocking(render).await?
}

/// leaderboard — `+lb doubts`, `+lb quiz` or `+lb mocks [test]`
#[poise::command(prefix_command)]
pub async fn lb(ctx: Context<'_>, #[rest] board: Option<String>) -> Result<(), Error> {
    let mut words = board.as_deref().unwrap_or("").split_whitespace();
    let Some(board) = words.next().map(str::to_lowercase) else {
        ctx.say("usage: `+lb doubts`, `+lb quiz` or `+lb mocks [test]`").await?;
        return Ok(());
    };
    let column = match board.as_str() {
        "doubts" => "doubts_solved",
        "quiz" => "questions_solved",
        "mocks" | "mock" => {
            // `+lb mocks [test] [csv|full]`
            let rest: Vec<&str> = words.collect();
            let full = rest.iter().any(|w| w.eq_ignore_ascii_case("csv") || w.eq_ignore_ascii_case("full"));
            let which = rest.iter().copied().find(|w| !w.eq_ignore_ascii_case("csv") && !w.eq_ignore_ascii_case("full"));
            return lb_mocks(ctx, which, full).await;
        }
        _ => {
            ctx.say("unknown leaderboard — use `+lb doubts`, `+lb quiz` or `+lb mocks`.").await?;
            return Ok(());
        }
    };
    if !check_cooldown(ctx, "lb", COOLDOWN).await {
        return Ok(());
    }

    let rows = match ctx.data().db.get_leaderboard(column, &ctx.data().config.excluded, 10).await {
        Ok(rows) => rows,
        Err(e) => {
            tracing::error!("lb db error {board}: {e}");
            ctx.say("couldn't fetch leaderboard, try again later.").await?;
            return Ok(());
        }
    };
    if rows.is_empty() {
        ctx.say("no data yet.").await?;
        return Ok(());
    }

    let card_rows: Vec<lb_card::LbRow> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| lb_card::LbRow {
            rank: i + 1,
            username: r.get("username").map_or("", |v| v.as_str()).to_string(),
            value: r.get(column).map_or(0, |v| v.as_i64()),
            detail: None,
        })
        .collect();

    let _typing = ctx.channel_id().start_typing(&ctx.serenity_context().http);
    let b = board.clone();
    let png = match render_blocking(move || lb_card::render(&b, &card_rows)).await {
        Ok(png) => png,
        Err(e) => {
            tracing::error!("lb render error {board}: {e}");
            ctx.say("couldn't generate leaderboard card, try again later.").await?;
            return Ok(());
        }
    };

    ctx.send(
        CreateReply::default()
            .attachment(serenity::CreateAttachment::bytes(png, format!("lb_{board}.png")))
            .components(vec![leaderboard_button(ctx)]),
    )
    .await?;
    Ok(())
}

/// Staff for `+lb mocks`: the listed users, or anyone with one of the listed roles.
pub(super) async fn is_mocks_staff(ctx: Context<'_>) -> bool {
    let cfg = &ctx.data().config;
    if cfg.mocks.staff_user_ids.contains(&ctx.author().id.get()) {
        return true;
    }
    let wanted = &cfg.mocks.staff_roles;
    if wanted.is_empty() {
        return false;
    }
    let Some(member) = ctx.author_member().await else { return false };
    let Some(guild) = ctx.guild() else { return false };
    member.roles.iter().any(|id| {
        let name = guild.roles.get(id).map(|r| r.name.as_str()).unwrap_or("");
        wanted.iter().any(|w| w.eq_ignore_ascii_case(name) || *w == id.get().to_string())
    })
}

/// `+lb mocks [test]`: JEE mock-test scores. Students' ranks are hidden on the
/// site, so by default only staff can run it, and the card goes to them by DM
/// unless they are in one of `mocks.channel_ids`.
/// `+lb mocks [test] csv` (or `full`): every attempt as a CSV, always by DM.
async fn lb_mocks(ctx: Context<'_>, which: Option<&str>, full: bool) -> Result<(), Error> {
    let mcfg = &ctx.data().config.mocks;
    let public = mcfg.is_public();
    if !public && !is_mocks_staff(ctx).await {
        ctx.say("the mock-test leaderboard is staff-only for now.").await?;
        return Ok(());
    }
    // the CSV has every student's answers: staff only, whatever the access setting
    if full && !is_mocks_staff(ctx).await {
        ctx.say("the full CSV is for staff. `+lb mocks` shows the leaderboard.").await?;
        return Ok(());
    }
    let Some(fs) = ctx.data().firestore.as_ref() else {
        ctx.say("the mock-test leaderboard isn't set up yet.").await?;
        return Ok(());
    };
    if !check_cooldown(ctx, "lb", COOLDOWN).await {
        return Ok(());
    }
    let _typing = ctx.channel_id().start_typing(&ctx.serenity_context().http);

    let now = chrono::Utc::now();
    let fetched = async {
        let tests = fs.tests().await?;
        let Some(test) = crate::mocks::pick_test(&tests, which, now).cloned() else {
            return anyhow::Ok(None);
        };
        let key = fs.key(&test.id).await?;
        let attempts = fs.attempts(&test.id).await?;
        anyhow::Ok(Some((test, key, attempts)))
    }
    .await;
    let (test, key, attempts) = match fetched {
        Ok(Some(x)) => x,
        Ok(None) => {
            let msg = match which {
                Some(w) => format!("no mock test called `{w}`. try `+lb mocks 1` or `+lb mocks sample`."),
                None => "no mock test has opened yet.".to_string(),
            };
            ctx.say(msg).await?;
            return Ok(());
        }
        Err(e) => {
            tracing::error!("lb mocks firestore error: {e:#}");
            ctx.say("couldn't fetch mock-test scores, try again later.").await?;
            return Ok(());
        }
    };

    if full {
        let csv = crate::mocks::full_csv(&key, &test, &attempts);
        let file = serenity::CreateAttachment::bytes(csv.into_bytes(), format!("mocks_{}_full.csv", test.id));
        let note = format!("{}: all {} attempts", crate::mocks::test_title(&test.id), attempts.len());
        let dm = ctx
            .author()
            .direct_message(ctx.http(), serenity::CreateMessage::new().content(note).add_file(file))
            .await;
        match dm {
            Ok(_) => ctx.say("sent the full mock-test CSV to your DMs.").await?,
            Err(e) => {
                tracing::warn!("lb mocks csv dm failed: {e}");
                ctx.say("couldn't DM you the CSV (are DMs from server members off?).").await?
            }
        };
        return Ok(());
    }

    // two boards: the weekend window, and everyone who has taken it (late included)
    let weekend = crate::mocks::rank(&key, &test, &attempts, now, false);
    let overall = crate::mocks::rank(&key, &test, &attempts, now, true);
    if overall.is_empty() {
        ctx.say(format!("no scored attempts yet for {}.", crate::mocks::test_title(&test.id))).await?;
        return Ok(());
    }
    let mut files = Vec::new();
    for (ranked, is_overall) in [(weekend, false), (overall, true)] {
        if ranked.is_empty() {
            continue;
        }
        let (board, rows) = crate::mocks::card(&test, &key, &ranked, is_overall);
        let png = match render_blocking(move || lb_card::render_board(&board, &rows)).await {
            Ok(png) => png,
            Err(e) => {
                tracing::error!("lb mocks render error {}: {e}", test.id);
                ctx.say("couldn't generate leaderboard card, try again later.").await?;
                return Ok(());
            }
        };
        let name = if is_overall { "overall" } else { "weekend" };
        files.push(serenity::CreateAttachment::bytes(png, format!("lb_mocks_{}_{name}.png", test.id)));
    }

    if public || mcfg.channel_ids.contains(&ctx.channel_id().get()) {
        let mut reply = CreateReply::default();
        for f in files {
            reply = reply.attachment(f);
        }
        ctx.send(reply).await?;
        return Ok(());
    }
    let dm = ctx.author().direct_message(ctx.http(), serenity::CreateMessage::new().add_files(files)).await;
    match dm {
        Ok(_) => ctx.say("sent the mock-test leaderboard to your DMs.").await?,
        Err(e) => {
            tracing::warn!("lb mocks dm failed: {e}");
            ctx.say("couldn't DM you the leaderboard (are DMs from server members off?).").await?
        }
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::fmt_time;

    #[test]
    fn formats_time_like_python() {
        assert_eq!(fmt_time(8040.0), "2h 14m");
        assert_eq!(fmt_time(125.0), "2m 5s");
        assert_eq!(fmt_time(4.256), "4.26s");
    }
}
