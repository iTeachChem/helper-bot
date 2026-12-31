# iTeachChem helper bot

The Discord bot of the iTeachChem server. It runs the daily quiz, keeps the
doubt and quiz leaderboards, shows the JEE mock-test leaderboards, greets new
doubt posts and guards the server against compromised accounts.

Written in Rust (poise / serenity), data in Turso, deployed on Zerops.

## Links

- JEE Main mock tests: https://iteachchem-mocks.web.app
- Question of the day: https://iteachchem-mocks.web.app/#daily
- iTeachChem Discord: https://discord.gg/KgBnb3zx5R
- iTeachChem video library: https://iteachchem.github.io/iteachchem-videos/

## What it does

- **Daily quiz** in #daily-question: four questions every evening, answers the
  next evening inside each question's thread. See [Daily quiz](#daily-quiz).
- **Weekly announcement** in #announcements: every Saturday at 09:00 IST the
  new mock test, pinging the Class 12 and JEE roles. A date in
  `[announce.dated]` gets its own one-off text instead.
- **Doubts forum**: greets every new post, pings the subject role that matches
  its tags, and closes solved posts with `+solved`, crediting the helpers.
- **Leaderboards and stats**: image cards for doubts solved, quiz questions
  solved, and the JEE mock tests.
- **Mock-test boards for the website**: the same boards as JSON for
  https://iteachchem-mocks.web.app.
- **Voice-note transcripts**: the bot adds a notepad reaction to the tutor's
  voice notes; click it and the transcript comes as a reply. Only accounts in
  `[transcripts] author_ids`: nobody else's audio is sent to the Gemini API.
- **Honeypot**: anyone who posts in the honeypot channel is softbanned
  (banned and unbanned at once: their messages from the last 7 days are deleted and they can rejoin).
  Admins and exempt roles are skipped.

## Commands

The prefix is `+`. Everyone can run a command unless it says otherwise.
`+stats` and `+lb` have a 10-second cooldown per person.

| Command | What it does |
|---|---|
| `+help` | Lists every command. |
| `+ping` | Shows the bot's response time. |
| `+avatar [@user]` | Shows your avatar, or someone else's. |
| `+stats [@user]` | Your stats card (or someone else's): quiz questions tried and solved, doubts solved, ranks. |
| `+lb doubts` | Top 10 by doubts solved. |
| `+lb quiz` | Top 10 by daily-quiz questions solved. |
| `+lb mocks [test]` | Mock-test leaderboard, one card: everyone who has taken the test, any day (each test is open the whole week, Saturday 09:00 to Friday 23:59 IST, and stays open for practice after). No test given: the latest one that has opened. `+lb mocks 2`, `+lb mocks sample`. |
| `+lb mocks <test> csv` | Staff only. Every attempt of that test as a CSV, by DM. |
| `+unsolved` | Doubt posts from the last 7 days that are not solved yet. |
| `+solved [@helper ...]` | In a doubt post: marks it solved, closes it, and credits each mentioned helper. The person who posted, a moderator, or a whitelisted user. |
| `+reopen` | In a doubt post: reopens a closed post. Moderators only. |
| `+quiz status` | Staff only. What is queued and what waits for its reveal, with answers so far. |
| `+quiz load` | Staff only. Loads the attached day files, then deletes the message so the keys stay hidden. Rarely needed (see below). |
| `+quiz preview <date>` | Staff only. That day's questions, keys and solutions, by DM. |
| `+quiz post [subject]` | Staff only. Reveals and posts now instead of waiting for the evening; without a subject, that day's 19:00 run is skipped. |

Staff are the accounts in `[mocks] staff_user_ids` and members with a role in
`[mocks] staff_roles`.

## Daily quiz

- **When:** Monday to Saturday at 19:00 IST, one question each for physics,
  chemistry, maths and biology, two minutes apart. Each question pings its
  subject role and gets its own thread.
- **Sunday:** no new questions; Saturday's answers go up at 19:00.
- **Answering:** A-D buttons for a multiple-choice question, an Answer box for
  a numerical one. One try each. Only the student sees their reply
  ("Saved: you chose B"); nobody sees anyone's answer before the reveal.
- **Reveal:** the next evening, before the new questions, the answer and
  solution go into each question's thread with "N of M got it right" and, for
  a multiple-choice question, how many chose A, B, C and D. The buttons come
  off and everyone who answered is credited, so `+lb quiz` and `+stats` count it.
- **Questions:** staff upload day files (`YYYY-MM-DD.json`) to the private
  question-bank channel. The bot loads them by itself (at start, every
  5 minutes and before each run) and posts what it loaded and the queue there.
  Questions and keys live only in the database, never in this repository.

Day file format (the date comes from the file name):

```json
{"questions": [{"subject": "Physics", "type": "mcq",
  "key": "B", "post": "question text (Discord markdown)",
  "reveal": "answer and solution (Discord markdown)"}]}
```

`type` is `mcq` or `numerical` (then `key` is the number). A question that was
already posted elsewhere can carry its `message_id` (and `reveal_id` once
revealed): the bot then reveals it in its thread and never posts it again.
Loading a date again updates it. A day file with no questions (`"questions": []`) takes that date off the schedule (questions not yet posted are removed).

## Mock-test boards for the website

`GET /mocks/<test>` returns the test's one board (`board`; `overall` is the same, kept
for old pages) as JSON: names and marks only, open to any site, cached for 60 seconds. `<test>` is `1`, `test1`,
`sample` or `latest`. Scoring matches the site: +4 right, -1 wrong, 0 blank;
ties on the total share a rank. `GET /health` is the readiness check.

The bot reads the tests, keys and attempts from the `iteachchem-mocks`
Firestore with a read-only service-account key (`FIRESTORE_SA_JSON`). To make
one: Google Cloud console, project iteachchem-mocks, IAM & Admin > Service
Accounts > create one with only the Cloud Datastore Viewer role > Keys > Add
key > JSON. Paste the file's contents into the Zerops secret, then delete the
file.

## Configuration

`config.toml` (committed, no secrets):

| Section | Keys |
|---|---|
| top level | `prefix`; `excluded` (names kept off leaderboards) |
| `[forum]` | doubts forum `channel_id`, `server_id`, `solved_tag_id`, `whitelist` (may run `+solved` anywhere); `[forum.tag_roles]` tag id to role id |
| `[honeypot]` | `channel_id`, `exempt_roles` |
| `[urls]` | `site_url` (the "View Full Leaderboard" button), `uptime_url` (not used yet) |
| `[mocks]` | `project_id`; `access` ("everyone" or "staff"); `staff_user_ids`; `staff_roles` (names or ids); `channel_ids` (staff mode: where cards may post) |
| `[quiz]` | `channel_id` (0 turns the quiz off); `post_time` (IST); `gap_secs`; `subjects`; `reveal_only_weekday`; `bank_channel_id`; `bank_author_ids` (who may upload day files); `[quiz.roles]` subject to role id |
| `[announce]` | `channel_id` (0 = off); `time` (IST); `weekday`; `roles` (pinged); `message` (`{roles}`, `{daily}` filled in); `[announce.dated]` "YYYY-MM-DD" to a one-off text |
| `[transcripts]` | `author_ids` (whose voice notes get transcripts; empty = off); `model` (Gemini model id) |
| `[cooldown_exempt_ids]` | `user_ids` who skip cooldowns |

Environment variables (secrets; see `.env.example`):

| Variable | Needed for |
|---|---|
| `BOT_TOKEN` | Discord login |
| `TURSO_DATABASE_URL`, `TURSO_AUTH_TOKEN` | the database |
| `LOG_WEBHOOK` | optional: warnings and errors to a Discord channel |
| `FIRESTORE_SA_JSON` | optional: `+lb mocks` and `/mocks` (raw or base64 JSON key) |
| `GEMINI_API_KEY` | optional: voice-note transcripts (Google AI Studio key; its daily limit is shared by everything in the same Google project) |
| `PORT` | optional: HTTP port, default 8080 |

## Deployment

Zerops service `bot` builds and deploys `main` by itself on every push
(`zerops.yml`: `cargo build --release --locked`, readiness check on
`/health`). Secrets are set as secret environment variables on the service.
Changes go in through pull requests; the GitHub Actions workflow runs the
tests on each one.

## Running it locally

1. Install Rust (stable).
2. Copy `.env.example` to `.env` and fill it in (`.env` is gitignored).
3. `cargo run`

`cargo test` runs the tests; `RENDER_OUT=<folder> cargo test` also writes
sample cards. The card templates are regenerated with the Python scripts in
`tools/template_gen/`.

## Layout

| Path | What |
|---|---|
| `src/commands/` | the commands |
| `src/announce.rs` | weekly announcement |
| `src/quiz.rs` | daily quiz: loading, posting, answers, reveal, credits |
| `src/mocks.rs` | mock-test scores from Firestore |
| `src/health.rs` | HTTP server: `/health`, `/mocks/<test>` |
| `src/events.rs` | forum greeting, honeypot |
| `src/transcripts.rs` | voice-note transcripts through the Gemini API |
| `src/db.rs` | Turso over its HTTP API |
| `src/render/` | stats and leaderboard image cards |
| `assets/` | fonts and card templates, built into the binary |

## Credits

- Krishna (github.com/KrishnaSSH): created the bot; Turso database, honeypot,
  logging; reviewed, hardened and deployed the Rust rewrite.
- Picchi (github.com/Picchiiii): stats and leaderboard cards, forum fixes,
  error handling.
- Arjun Aditya (github.com/nermalcat69): dependency cleanup.
- iTeachChem (github.com/iteachc): project owner. Built the daily quiz
  (posting, answer buttons, reveals in threads, `+lb quiz`), the JEE Main mock
  tests and their leaderboards (`+lb mocks`, the `/mocks` JSON), the mock-test
  site https://iteachchem-mocks.web.app, and the leaderboard redesign.
- The Rust port and later features were written with Claude (AI).

MIT licensed (see LICENSE).
