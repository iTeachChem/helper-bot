mod announce;
mod commands;
mod config;
mod db;
mod error;
mod events;
mod health;
mod log;
mod mocks;
mod quiz;
mod render;
mod transcripts;

use std::sync::Arc;

use anyhow::Context as _;
use poise::serenity_prelude as serenity;

pub struct Data {
    pub config: Arc<config::Config>,
    pub db: db::Db,
    pub http: reqwest::Client,
    pub cooldowns: commands::Cooldowns,
    /// forum posts already greeted, so a repeated THREAD_CREATE doesn't greet twice
    pub greeted: std::sync::Mutex<std::collections::HashSet<u64>>,
    /// None when FIRESTORE_SA_JSON is unset; `+lb mocks` then says it isn't set up
    pub firestore: Option<Arc<mocks::Firestore>>,
    /// None when GEMINI_API_KEY is unset; voice notes then get no transcripts
    pub gemini_key: Option<String>,
    /// voice notes transcribed or being transcribed, so two clicks give one transcript
    pub transcribed: std::sync::Mutex<std::collections::HashSet<u64>>,
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;
pub type Context<'a> = poise::Context<'a, Data, Error>;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv();

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    log::init(http.clone());


    let token = std::env::var("BOT_TOKEN").context("BOT_TOKEN is not set")?;
    let config = Arc::new(config::Config::load("config.toml")?);

    let db = db::Db::from_env(http.clone())?;
    db.init().await?;
    db.set_started_at().await?;
    tracing::info!("setup: db initialised and started_at recorded");

    // a bad mock-test key only disables `+lb mocks`, it doesn't stop the bot
    let firestore = match mocks::Firestore::from_env(http.clone(), &config.mocks.project_id) {
        Ok(f) => f.map(Arc::new),
        Err(e) => {
            tracing::error!("mocks: {e:#}");
            None
        }
    };
    tracing::info!("setup: mock-test leaderboard {}", if firestore.is_some() { "enabled" } else { "not configured" });
    // /health, and /mocks/<test> for the mock-test site's leaderboards
    tokio::spawn(health::serve(firestore.clone()));

    let gemini_key = std::env::var("GEMINI_API_KEY").ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    tracing::info!("setup: voice-note transcripts {}", if gemini_key.is_some() { "enabled" } else { "not configured" });

    let data = Data {
        config: config.clone(),
        db,
        http,
        cooldowns: Default::default(),
        greeted: Default::default(),
        firestore,
        gemini_key,
        transcribed: Default::default(),
    };

    let framework = poise::Framework::builder()
        .options(poise::FrameworkOptions {
            commands: commands::all(),
            prefix_options: poise::PrefixFrameworkOptions {
                prefix: Some(config.prefix.clone()),
                mention_as_prefix: false,
                case_insensitive_commands: false,
                ..Default::default()
            },
            on_error: |err| Box::pin(error::on_error(err)),
            event_handler: |ctx, event, _framework, data| Box::pin(events::handle(ctx, event, data)),
            ..Default::default()
        })
        .setup(|ctx, ready, _framework| {
            Box::pin(async move {
                tracing::info!("bot: logged in as {} (id: {})", ready.user.name, ready.user.id);
                tokio::spawn(quiz::scheduler(ctx.http.clone(), data.db.clone(), data.config.clone()));
                tokio::spawn(announce::scheduler(ctx.http.clone(), data.db.clone(), data.config.clone()));
                Ok(data)
            })
        })
        .build();

    let intents = serenity::GatewayIntents::non_privileged()
        | serenity::GatewayIntents::MESSAGE_CONTENT
        | serenity::GatewayIntents::GUILD_MEMBERS;

    // keep the cache small: no message cache
    let mut cache = serenity::cache::Settings::default();
    cache.max_messages = 0;

    let mut client = serenity::ClientBuilder::new(token, intents)
        .framework(framework)
        .cache_settings(cache)
        .await?;
    client.start().await?;
    Ok(())
}
