![Discord for Ballista](assets/thumbnail.png)

# Discord for Ballista

A native Rust Discord control suite built for **[Ballista](https://github.com/oparada1988/Ballista)** over local Discord IPC/RPC — zero Python or StreamController bridge required.

> **Branch Notice**: This `DiscordSC-Ballista` branch contains the native Rust Ballista plugin (`com_oparada_BallistaDiscord`). The legacy StreamController Python plugin remains untouched on the `main` branch.

---

## Highlights

- **Native Rust Performance & Local IPC**: Connects directly to your local Discord desktop client (native Linux, Snap, Flatpak, plus Flatpak host bridge fallback) with automatic OAuth2 token refresh and optional one-time import of existing DiscordSC credentials.
- **Bespoke Animated Key Icons (Event-Driven One-Shot Only)**: Bundles all 10 custom 30 FPS animated Discord action clips (`assets/animations/*.gif`) — mic slash sweep on Mute/Unmute, headset slash sweep on Deafen/Undeafen, Push-to-Talk pulse, Input Mode morph, Voice Channel join/leave waves, Soundboard airhorn blast, Text Channel `#` ping ripple, Notification ringing bell & dismiss sparkle, Server Status radar pulse, and Call Mixer waveform. Clips play **strictly once** on action or state change and immediately return to **0 FPS / 0 CPU idle** (never looping).
- **2-State Custom Icon Support**: Stateful key actions (`Mute`, `Deafen`, `Push to Talk`, `Input Mode`, `Voice Channel`) declare 2 states so Ballista's Appearance panel lets you assign custom per-state icons cleanly.
- **Stream Deck + Touch Strip Dials**:
  - **Call Mixer Dial**: Transparent `200×100` glass card with circular participant avatar, solid green speaking ring / red muted ring, `0–200%` volume bar, interactive touch-zones (tap avatar to mute, tap bar to jump volume, tap right/swipe to cycle speakers), dial press to mute, and 0.55s dial hold to reset volume to `100%`.
  - **Mic Input Volume Dial (`Discord Mute`)**: Rotate to adjust Discord mic input volume (`0–100%`), press/tap to toggle mute, tap bar to jump volume.
  - **Voice Output Volume Dial (`Discord Deafen`)**: Rotate to adjust Discord voice output volume (`0–200%`), press/tap to toggle deafen, tap bar to jump volume.
  - **Voice Channel Carousel Dial (`Voice Channel Switch`)**: Rotate to scroll voice channels in your chosen server, press/tap to join or leave.

---

## Actions (10 Total)

- **Discord Mute** *(Keys · Dials · Touchscreen)* — Toggle mic mute on keys; control Discord mic input volume + mute on dials.
- **Discord Deafen** *(Keys · Dials · Touchscreen)* — Toggle deafen on keys; control Discord voice output volume + deafen on dials.
- **Push to Talk** *(Keys)* — Hold key to unmute and speak; release to mute (configurable *Mute Mic on Connect* switch).
- **Discord Input Mode** *(Keys)* — Toggle between Voice Activity and Push to Talk.
- **Soundboard Sound** *(Keys)* — Play server or default Discord soundboard clips with custom emoji / Twemoji artwork and one-shot soundwave ripple.
- **Voice Channel Switch** *(Keys · Dials · Touchscreen)* — Join or leave a pinned voice channel on keys, or scroll and join server voice channels on dials.
- **Text Channel Switch** *(Keys)* — Jump straight to a pinned text or announcement channel.
- **Server Status** *(Keys)* — Live server icon, online member count badge, and unread message pill; press to open server and clear unreads.
- **Discord Notifications** *(Keys)* — Cycling unread DM/mention sender avatars (5s) with red unread capsule; tap to open active DM or hold `0.55s` (with live progress ring) to clear all.
- **Discord Call Mixer** *(Keys · Dials · Touchscreen)* — Per-participant call volume & mute mixer with speaker cycling, bot filtering, and optional server/channel pinning.

---

## Setup Instructions

### 1. Create a Discord Developer Application

1. Open the [Discord Developer Portal](https://discord.com/developers/applications).
2. Click **New Application** and give it a name (e.g., `Ballista Discord`).
3. Open the **OAuth2** tab, add Redirect URI `http://localhost:9000`, and click **Save Changes**.

### 2. Configure in Ballista

1. Open **Ballista → Plugin Settings → Discord**.
2. Paste your **Client ID** (from **General Information**) and **Client Secret** (from **OAuth2**).
3. Confirm **Redirect URI** is `http://localhost:9000` and click **Save & Reconnect**.
4. Ensure the Discord desktop client is running, then click **Authorize** and approve the prompt in Discord.

---

## Building & Packaging

```bash
chmod +x build-package.sh
./build-package.sh
```

Generates the release package at `dist/Ballista-Discord-v<version>-linux-<arch>.zip`.
