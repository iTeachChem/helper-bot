# English voice notes

New Discord voice messages from human senders in the configured server receive an automatic transcript reply in the original channel. This includes restricted channels visible to the bot. DMs, the honeypot, bots and ordinary uploads are excluded. Announce the change before enabling it. To disable, set enabled to false under [transcripts] and restart.

The original author can add the notepad reaction to an older message or retry a failed one. The bot marks failures with a notepad. Duplicate suppression is in memory and resets after a restart or cache rollover. A failure after posting one part may leave a partial transcript.

Recognition is English only. Mixed-language speech and formulas can be inaccurate. Audio stays in memory on the bot host and the reply goes to Discord. There is no Gemini fallback. Up to 16 jobs can be outstanding, one at a time. Each has a 14 MB, ten minute audio and 120 second processing limit.

## Setup

Zerops builds a standalone x86-64 Linux Python runtime with the model via tools/build-voice.sh. It requires curl, tar, sha256sum, glibc 2.28 or newer and outbound build access. The runtime uses the bundled cache offline. Keep existing bot credentials unchanged. Test the Linux build and a new voice note plus a retry in a private channel before broader rollout.

For local testing use Python 3.12, install voice-requirements.txt in a virtual environment and run python voice.py --prepare once. Set ASR_PYTHON to that interpreter. Run cargo test --locked. To exercise the worker set VOICE_FIXTURE to an Ogg Opus recording containing the words chemistry, boiling point, oxidation state and potassium permanganate. Run cargo test --locked local_audio -- --ignored. The pinned tinyasr binding exposes its in-memory batch decoder through a private interface. Repeat this test before upgrading it.
