//! Weekly announcement: once a week (`weekday`, at `time` IST) the bot posts
//! `message` in `channel_id`, pinging `roles`. A date listed in `dated` gets
//! that text instead, on that date whatever the weekday (a one-off notice).
//! `{roles}` in a message becomes the role pings, `{daily}` the daily-question
//! channel. Posted at most once a day, also across restarts.

use std::sync::Arc;
use std::time::Duration;

use chrono::{Datelike, NaiveDate, Weekday};
use poise::serenity_prelude as serenity;

use crate::config::{AnnounceConfig, Config};
use crate::db::Db;
use crate::quiz::{ist_now, parse_hhmm};

const LAST_DAY: &str = "announce_last_day";
const TICK: Duration = Duration::from_secs(30);

/// The text to post on `date`, with the placeholders filled in, or None.
pub fn message_for(ac: &AnnounceConfig, daily_channel: u64, date: NaiveDate) -> Option<String> {
    let key = date.to_string();
    let raw = match ac.dated.get(&key) {
        Some(m) => m.clone(),
        None => {
            let day: Weekday = ac.weekday.trim().parse().ok()?;
            if date.weekday() != day || ac.message.trim().is_empty() {
                return None;
            }
            ac.message.clone()
        }
    };
    let roles = ac.roles.iter().map(|r| format!("<@&{r}>")).collect::<Vec<_>>().join(" ");
    let daily = if daily_channel != 0 { format!("<#{daily_channel}>") } else { "#daily-question".into() };
    Some(raw.replace("{roles}", &roles).replace("{daily}", &daily).trim().to_string())
}

/// Checks every 30 s; from `time` (IST) on the right day, posts once.
pub async fn scheduler(http: Arc<serenity::Http>, db: Db, config: Arc<Config>) {
    let ac = &config.announce;
    if ac.channel_id == 0 {
        tracing::info!("announce: off ([announce] channel_id is 0)");
        return;
    }
    let Some(at) = parse_hhmm(&ac.time) else {
        tracing::error!("announce: time '{}' is not HH:MM; announcements off", ac.time);
        return;
    };
    tracing::info!("announce: {} at {} IST in channel {}, {} dated", ac.weekday, ac.time, ac.channel_id, ac.dated.len());
    loop {
        tokio::time::sleep(TICK).await;
        let now = ist_now();
        if now.time() < at {
            continue;
        }
        let date = now.date_naive();
        let Some(text) = message_for(ac, config.quiz.channel_id, date) else { continue };
        let today = date.to_string();
        match db.meta_get(LAST_DAY).await {
            Ok(Some(d)) if d == today => continue,
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("announce: could not read {LAST_DAY}: {e:#}");
                continue;
            }
        }
        // mark first: a crash mid-post must not post twice
        if let Err(e) = db.meta_set(LAST_DAY, &today).await {
            tracing::warn!("announce: could not set {LAST_DAY}: {e:#}");
            continue;
        }
        let roles: Vec<serenity::RoleId> = ac.roles.iter().map(|r| serenity::RoleId::new(*r)).collect();
        let msg = serenity::CreateMessage::new()
            .content(text)
            .allowed_mentions(serenity::CreateAllowedMentions::new().roles(roles));
        match serenity::ChannelId::new(ac.channel_id).send_message(&http, msg).await {
            Ok(m) => tracing::info!("announce: posted {today} ({})", m.id),
            Err(e) => tracing::error!("announce: post failed: {e:#}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn cfg() -> AnnounceConfig {
        AnnounceConfig {
            channel_id: 1,
            time: "09:00".into(),
            weekday: "Sat".into(),
            roles: vec![11, 22],
            message: "{roles} weekly, see {daily}".into(),
            dated: HashMap::from([("2026-12-22".to_string(), "{roles} one-off".to_string())]),
        }
    }

    #[test]
    fn weekly_on_its_weekday_only() {
        let c = cfg();
        let sat = NaiveDate::from_ymd_opt(2026, 12, 26).unwrap();
        assert_eq!(message_for(&c, 5, sat).unwrap(), "<@&11> <@&22> weekly, see <#5>");
        let fri = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        assert_eq!(message_for(&c, 5, fri), None);
    }

    #[test]
    fn dated_wins_on_any_weekday() {
        let c = cfg();
        let tue = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        assert_eq!(message_for(&c, 5, tue).unwrap(), "<@&11> <@&22> one-off");
    }

    #[test]
    fn repo_config_messages() {
        let c = crate::config::Config::load("config.toml").unwrap();
        let sat = NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        let m = message_for(&c.announce, c.quiz.channel_id, sat).unwrap();
        assert!(m.starts_with("<@&1226389378163802215> <@&1226386615430021120> https://iteachchem-mocks.web.app/"));
        assert!(m.contains("<#1571585796400611378>"));
        let tue = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        assert!(message_for(&c.announce, c.quiz.channel_id, tue).unwrap().contains("whole week"));
    }
}
