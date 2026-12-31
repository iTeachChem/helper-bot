use std::collections::HashMap;

use anyhow::Context as _;
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct ForumConfig {
    pub server_id: u64,
    pub channel_id: u64,
    pub solved_tag_id: u64,
    pub whitelist: Vec<u64>,
    #[serde(deserialize_with = "id_map")]
    pub tag_roles: HashMap<u64, u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct HoneypotConfig {
    pub channel_id: u64,
    pub exempt_roles: Vec<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct UrlsConfig {
    pub site_url: String,
    pub uptime_url: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct CooldownExemptConfig {
    pub user_ids: Vec<u64>,
}

/// `+lb mocks`: JEE mock-test scores from the mock site's Firestore.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct MocksConfig {
    pub project_id: String,
    /// "staff" (staff_user_ids and members with a staff_roles role) or "everyone"
    pub access: String,
    pub staff_user_ids: Vec<u64>,
    /// role names (case-insensitive) or role ids, as strings
    pub staff_roles: Vec<String>,
    /// staff-only mode: channels where the card is posted in the channel;
    /// anywhere else it goes to the staff member by DM
    pub channel_ids: Vec<u64>,
}

impl Default for MocksConfig {
    fn default() -> Self {
        Self { project_id: "iteachchem-mocks".into(), access: "staff".into(), staff_user_ids: vec![], staff_roles: vec![], channel_ids: vec![] }
    }
}

impl MocksConfig {
    pub fn is_public(&self) -> bool {
        self.access.eq_ignore_ascii_case("everyone")
    }
}

/// Daily quiz: one question per subject a day, see src/quiz.rs.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct QuizConfig {
    /// channel the questions go to; 0 = daily quiz off
    pub channel_id: u64,
    /// IST, "HH:MM"
    pub post_time: String,
    /// seconds between the subjects' posts
    pub gap_secs: u64,
    /// posting order; each needs questions in the bank
    pub subjects: Vec<String>,
    /// weekday with the reveal but no new questions ("Sun"); "" = new questions every day
    pub reveal_only_weekday: String,
    /// private staff channel the day files are uploaded to; 0 = only `+quiz load`
    pub bank_channel_id: u64,
    /// who may upload day files there (users or bots)
    pub bank_author_ids: Vec<u64>,
    /// subject -> role pinged on that subject's question
    pub roles: HashMap<String, u64>,
}

impl Default for QuizConfig {
    fn default() -> Self {
        Self {
            channel_id: 0,
            post_time: "19:00".into(),
            gap_secs: 120,
            subjects: vec!["physics".into(), "chemistry".into(), "maths".into(), "biology".into()],
            reveal_only_weekday: "Sun".into(),
            bank_channel_id: 0,
            bank_author_ids: vec![],
            roles: HashMap::new(),
        }
    }
}

/// Weekly announcement, see src/announce.rs.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct AnnounceConfig {
    /// channel it goes to; 0 = off
    pub channel_id: u64,
    /// IST, "HH:MM"
    pub time: String,
    /// "Sat"
    pub weekday: String,
    /// roles pinged (`{roles}` in the message)
    pub roles: Vec<u64>,
    /// the weekly text; `{roles}` and `{daily}` are filled in
    pub message: String,
    /// "YYYY-MM-DD" -> text posted on that date instead (any weekday)
    pub dated: HashMap<String, String>,
}

impl Default for AnnounceConfig {
    fn default() -> Self {
        Self { channel_id: 0, time: "09:00".into(), weekday: "Sat".into(), roles: vec![], message: String::new(), dated: HashMap::new() }
    }
}

/// Voice-note transcripts, see src/transcripts.rs.
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct TranscriptsConfig {
    /// only voice notes from these accounts are transcribed; empty = off
    pub author_ids: Vec<u64>,
    /// Gemini model id
    pub model: String,
}

impl Default for TranscriptsConfig {
    fn default() -> Self {
        Self { author_ids: vec![], model: "gemini-3.5-flash-lite".into() }
    }
}

#[derive(Debug, Deserialize)]
pub struct Config {
    #[serde(default = "default_prefix")]
    pub prefix: String,
    #[serde(default)]
    pub forum: ForumConfig,
    #[serde(default)]
    pub honeypot: HoneypotConfig,
    // usernames excluded from leaderboards
    #[serde(default)]
    pub excluded: Vec<String>,
    #[serde(default)]
    pub urls: UrlsConfig,
    #[serde(default, rename = "cooldown_exempt_ids")]
    pub cooldown_exempt: CooldownExemptConfig,
    #[serde(default)]
    pub mocks: MocksConfig,
    #[serde(default)]
    pub quiz: QuizConfig,
    #[serde(default)]
    pub announce: AnnounceConfig,
    #[serde(default)]
    pub transcripts: TranscriptsConfig,
}

fn default_prefix() -> String {
    "$".into()
}

// toml table keys are always strings, so tag -> role pairs need converting
fn id_map<'de, D: serde::Deserializer<'de>>(d: D) -> Result<HashMap<u64, u64>, D::Error> {
    let raw = HashMap::<String, u64>::deserialize(d)?;
    raw.into_iter()
        .map(|(k, v)| k.trim().parse::<u64>().map(|k| (k, v)).map_err(serde::de::Error::custom))
        .collect()
}

impl Config {
    pub fn load(path: &str) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?;
        let cfg: Config = toml::from_str(&text).with_context(|| format!("parsing {path}"))?;

        let critical = [
            ("forum.server_id", cfg.forum.server_id),
            ("forum.channel_id", cfg.forum.channel_id),
            ("forum.solved_tag_id", cfg.forum.solved_tag_id),
            ("honeypot.channel_id", cfg.honeypot.channel_id),
        ];
        for (name, val) in critical {
            if val == 0 {
                tracing::warn!("config: '{name}' is 0 - events for this value will be silently ignored");
            }
        }
        Ok(cfg)
    }

    pub fn is_cooldown_exempt(&self, user_id: u64) -> bool {
        self.cooldown_exempt.user_ids.contains(&user_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repo_config() {
        let cfg = Config::load("config.toml").unwrap();
        assert_eq!(cfg.prefix, "+");
        assert_eq!(cfg.forum.tag_roles.len(), 4);
        assert_eq!(cfg.forum.tag_roles[&1571585731158089761], 1227988359910260737);
        assert!(cfg.is_cooldown_exempt(989106479699210310));
        assert_eq!(cfg.excluded, vec!["iteachchem".to_string()]);
        assert_eq!(cfg.mocks.project_id, "iteachchem-mocks");
        assert!(cfg.mocks.is_public());
        assert_eq!(cfg.mocks.staff_user_ids, vec![1035556259417571408]);
        assert_eq!(cfg.mocks.staff_roles, vec!["iTeachChem".to_string()]);
        assert_eq!(cfg.quiz.post_time, "19:00");
        assert_eq!(cfg.quiz.gap_secs, 120);
        assert_eq!(cfg.quiz.subjects, vec!["physics", "chemistry", "maths", "biology"]);
        assert_eq!(cfg.quiz.channel_id, 1571585796400611378);
        assert_eq!(cfg.quiz.reveal_only_weekday, "Sun");
        assert_eq!(cfg.quiz.bank_channel_id, 1581816410076741834);
        assert_eq!(cfg.quiz.roles["maths"], 1227988399579730072);
        assert_eq!(cfg.announce.channel_id, 1571575488894205962);
        assert_eq!(cfg.transcripts.author_ids, vec![1035556259417571408]);
        assert_eq!(cfg.transcripts.model, "gemini-3.5-flash-lite");
        assert_eq!(cfg.announce.time, "09:00");
        assert_eq!(cfg.announce.weekday, "Sat");
        assert_eq!(cfg.announce.roles, vec![1226389378163802215, 1226386615430021120]);
    }
}
