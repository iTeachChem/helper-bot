//! Local English transcripts for Discord voice notes.

use std::time::Duration;

use anyhow::Context as _;
use tokio::io::AsyncWriteExt;
use poise::serenity_prelude as serenity;
use crate::Data;

/// spiral notepad, written as escapes; Discord sends it with the variation selector
const NOTEPAD: &str = "\u{1F5D2}\u{FE0F}";
const MAX_BYTES: u32 = 14_000_000;
/// an embed description holds 4096 characters
const CHUNK: usize = 3900;
static WORKER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static QUEUE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(16);

fn is_notepad(r: &serenity::ReactionType) -> bool {
    matches!(r, serenity::ReactionType::Unicode(s) if s.trim_end_matches('\u{FE0F}') == NOTEPAD.trim_end_matches('\u{FE0F}'))
}

fn notepad() -> serenity::ReactionType {
    serenity::ReactionType::Unicode(NOTEPAD.into())
}

fn eligible(enabled: bool, guild: Option<u64>, server: u64, bot: bool, voice: bool) -> bool {
    enabled && guild == Some(server) && !bot && voice
}

fn voice_note<'a>(message: &'a serenity::Message, data: &Data) -> Option<&'a serenity::Attachment> {
    if message.channel_id.get() == data.config.honeypot.channel_id || !eligible(
        data.config.transcripts.enabled, message.guild_id.map(|g| g.get()), data.config.forum.server_id,
        message.author.bot, message.flags.is_some_and(|f| f.contains(serenity::MessageFlags::IS_VOICE_MESSAGE)),
    ) {
        return None;
    }
    message.attachments.first()
}

pub async fn on_message(ctx: &serenity::Context, message: &serenity::Message, data: &Data) {
    if let Some(audio) = voice_note(message, data) {
        process(ctx, message, data, audio).await;
    }
}

pub async fn on_reaction(ctx: &serenity::Context, reaction: &serenity::Reaction, data: &Data) {
    if !data.config.transcripts.enabled { return; }
    let Some(user) = reaction.user_id else { return };
    let me = ctx.cache.current_user().id;
    if user == me
        || !is_notepad(&reaction.emoji)
        || reaction.guild_id.map(|g| g.get()) != Some(data.config.forum.server_id)
        || reaction.member.as_ref().is_some_and(|m| m.user.bot)
    {
        return;
    }
    let message = match ctx.http.get_message(reaction.channel_id, reaction.message_id).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("transcripts: could not read message {}: {e}", reaction.message_id);
            return;
        }
    };
    if user == message.author.id {
        on_message(ctx, &message, data).await;
    }
}

async fn process(ctx: &serenity::Context, message: &serenity::Message, data: &Data, audio: &serenity::Attachment) {
    {
        // two clicks at once must not give two transcripts
        let mut seen = data.transcribed.lock().unwrap();
        if seen.len() > 1000 {
            seen.clear();
        }
        if !seen.insert(message.id.get()) {
            return;
        }
    }

    let result = transcribe(&data.http, audio).await;
    match result {
        Ok(text) if post(ctx, message, &text).await => {
            if message.reactions.iter().any(|r| r.me && is_notepad(&r.reaction_type)) {
                let _ = message.channel_id.delete_reaction(&ctx.http, message.id, None, notepad()).await;
            }
            return;
        }
        Err(_) => tracing::warn!("Local recognition failed for {}", message.id),
        _ => {}
    }
    data.transcribed.lock().unwrap().remove(&message.id.get());
    let _ = message.react(ctx, notepad()).await;
}

async fn transcribe(http: &reqwest::Client, audio: &serenity::Attachment) -> anyhow::Result<String> {
    let _slot = QUEUE.try_acquire()?;
    let _worker = WORKER.acquire().await?;
    tokio::time::timeout(Duration::from_secs(120), async {
        anyhow::ensure!(audio.size <= MAX_BYTES);
        let mut response = http.get(&audio.url).send().await?.error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(bytes.len() + chunk.len() <= MAX_BYTES as usize);
            bytes.extend_from_slice(&chunk);
        }
        recognize(&bytes).await
    }).await?
}

async fn recognize(bytes: &[u8]) -> anyhow::Result<String> {
    use std::process::Stdio;
    let mut cmd = tokio::process::Command::new(std::env::var_os("ASR_PYTHON").unwrap_or_else(|| "python3".into()));
    cmd.env_clear();
    for name in ["PATH", "HOME", "USERPROFILE", "LOCALAPPDATA", "SYSTEMROOT", "TEMP", "TMP", "PYTHONPATH"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let mut child = cmd.arg("voice.py").kill_on_drop(true)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    child.stdin.take().context("recognizer stdin")?.write_all(bytes).await?;
    let result = child.wait_with_output().await?;
    anyhow::ensure!(result.status.success());
    let text = String::from_utf8(result.stdout)?;
    anyhow::ensure!(!text.trim().is_empty());
    Ok(text.trim().to_owned())
}

fn reply_to(message: &serenity::Message) -> serenity::CreateMessage {
    serenity::CreateMessage::new()
        .reference_message(message)
        .allowed_mentions(serenity::CreateAllowedMentions::new().replied_user(false))
}

/// Posts the transcript; true if at least its first part went out.
async fn post(ctx: &serenity::Context, message: &serenity::Message, text: &str) -> bool {
    for (i, part) in split(text, CHUNK).into_iter().enumerate() {
        let mut embed = serenity::CreateEmbed::new().description(part).color(0x5865F2);
        if i == 0 {
            embed = embed.title("Transcript");
        }
        if let Err(e) = message.channel_id.send_message(&ctx.http, reply_to(message).embed(embed)).await {
            tracing::error!("transcripts: could not post part {} for {}: {e}", i + 1, message.id);
            return i > 0;
        }
    }
    true
}

/// Splits at line breaks or spaces into parts of at most `max` characters.
fn split(text: &str, max: usize) -> Vec<String> {
    let mut parts = Vec::new();
    let mut rest = text.trim();
    while let Some((limit, _)) = rest.char_indices().nth(max) {
        let head = &rest[..limit];
        let cut = head.rfind('\n').or_else(|| head.rfind(' ')).filter(|&c| c > 0).unwrap_or(limit);
        parts.push(rest[..cut].trim_end().to_string());
        rest = rest[cut..].trim_start();
    }
    if !rest.is_empty() {
        parts.push(rest.to_string());
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_human_senders_only_in_configured_server() {
        assert!(eligible(true, Some(1), 1, false, true));
        assert!(!eligible(true, None, 1, false, true));
        assert!(!eligible(true, Some(2), 1, false, true));
        assert!(!eligible(true, Some(1), 1, true, true));
        assert!(!eligible(true, Some(1), 1, false, false));
        assert!(!eligible(false, Some(1), 1, false, true));
    }

    #[tokio::test]
    #[ignore = "requires a local English fixture and offline model"]
    async fn local_audio() {
        let audio = std::fs::read(std::env::var("VOICE_FIXTURE").unwrap()).unwrap();
        let text = recognize(&audio).await.unwrap().to_lowercase();
        for phrase in ["chemistry", "boiling point", "oxidation state", "potassium permanganate"] {
            assert!(text.contains(phrase));
        }
        assert!(recognize(b"invalid").await.is_err());
    }

    #[test]
    fn splits_long_text() {
        assert_eq!(split("short", 10), vec!["short"]);
        assert_eq!(split("aaa bbb ccc", 8), vec!["aaa bbb", "ccc"]);
        assert_eq!(split("aaaaaa", 4), vec!["aaaa", "aa"]);
        let long = "\u{e9}t\u{e9} ".repeat(3000);
        let parts = split(&long, CHUNK);
        assert!(parts.len() > 1 && parts.iter().all(|p| p.chars().count() <= CHUNK));
        assert_eq!(parts.join(" "), long.trim());
    }

    #[test]
    fn knows_the_notepad() {
        assert!(is_notepad(&notepad()));
        assert!(is_notepad(&serenity::ReactionType::Unicode("\u{1F5D2}".into())));
        assert!(!is_notepad(&serenity::ReactionType::Unicode("\u{2764}".into())));
    }
}
