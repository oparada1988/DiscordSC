![Discord for Ballista](assets/thumbnail.png)

# Discord for Ballista

A native Rust Discord control suite built for **[Ballista](https://github.com/oparada1988/Ballista)** over local Discord IPC/RPC — zero Python or StreamController bridge required.

> **Branch Notice**: This `DiscordSC-Ballista` branch contains the native Rust Ballista plugin (`com_oparada_BallistaDiscord`). The legacy StreamController Python plugin remains untouched on the `main` branch.

---

## Highlights

- **Official Discord + Third-Party Client Support (Vesktop, Equibop, Legcord, ArmCord)**:
  - **Official Discord (Local IPC)**: Connects directly to native Linux, Snap, and Flatpak Discord (Stable / PTB / Canary) with automatic OAuth2 token refresh.
  - **Third-Party Clients via DevTools Bridge (`--remote-debugging-port`)**: Full 12-action support for **Vesktop, Equibop, Legcord, ArmCord, and Discord Web** with **zero Discord OAuth2 setup** and **zero custom Vencord build**.
  - **Vencord / Equicord Companion Plugin (`BallistaRPC`)**: Localhost WebSocket bridge (`ws://127.0.0.1:6469`) for users who prefer an in-client toggle with no launch flags.
- **Bespoke Animated Key Icons (Event-Driven One-Shot Only)**: Bundles custom 30 FPS animated Discord action clips (`assets/animations/*.gif`) — mic slash sweep on Mute/Unmute, headset slash sweep on Deafen/Undeafen, Push-to-Talk pulse, Input Mode morph, Voice Channel join/leave waves, Soundboard airhorn blast, Text Channel `#` ping ripple, Notification ringing bell & dismiss sparkle, Server Status radar pulse, and Call Mixer waveform — plus crisp native 2-state icons for Camera and Screen Share. Clips play **strictly once** on action or state change and immediately return to **0 FPS / 0 CPU idle** (never looping).
- **2-State Custom Icon Support**: All 7 stateful key actions (`Mute`, `Deafen`, `Push to Talk`, `Input Mode`, `Discord Camera`, `Screen Share`, `Voice Channel`) declare 2 states so Ballista's Appearance panel lets you assign custom per-state icons cleanly.
- **Stream Deck + Touch Strip Dials**:
  - **Call Mixer Dial**: Transparent `200×100` glass card with circular participant avatar, solid green speaking ring / red muted ring, `0–200%` volume bar, interactive touch-zones (tap avatar to mute, tap bar to jump volume, tap right/swipe to cycle speakers), dial press to mute, and 0.55s dial hold to reset volume to `100%`.
  - **Mic Input Volume Dial (`Discord Mute`)**: Rotate to adjust Discord mic input volume (`0–100%`), press/tap to toggle mute, tap bar to jump volume.
  - **Voice Output Volume Dial (`Discord Deafen`)**: Rotate to adjust Discord voice output volume (`0–200%`), press/tap to toggle deafen, tap bar to jump volume.
  - **Voice Channel Carousel Dial (`Voice Channel Switch`)**: Rotate to scroll voice channels in your chosen server, press/tap to join or leave.

---

## Actions (12 Total)

- **Discord Mute** *(Keys · Dials · Touchscreen)* — Toggle mic mute on keys; control Discord mic input volume + mute on dials.
- **Discord Deafen** *(Keys · Dials · Touchscreen)* — Toggle deafen on keys; control Discord voice output volume + deafen on dials.
- **Push to Talk** *(Keys)* — Hold key to unmute and speak; release to mute (configurable *Mute Mic on Connect* switch).
- **Discord Input Mode** *(Keys)* — Toggle between Voice Activity and Push to Talk.
- **Discord Camera** *(Keys)* — Instant 1-click camera/video toggle during a voice call with live ON/OFF status sync *(full toggle via Vesktop/Third-Party Bridge or BallistaRPC; live status syncs on Official Discord IPC)*.
- **Screen Share** *(Keys)* — Press during a voice call to open the client/Wayland screen picker (complete the Wayland/GNOME prompt on screen to go live); press again while live for an instant 1-click stop *(full control via Vesktop/Third-Party Bridge or BallistaRPC; live status syncs on Official Discord IPC)*.
- **Soundboard Sound** *(Keys)* — Play server or default Discord soundboard clips with custom emoji / Twemoji artwork and one-shot soundwave ripple.
- **Voice Channel Switch** *(Keys · Dials · Touchscreen)* — Join or leave a pinned voice channel on keys, or scroll and join server voice channels on dials.
- **Text Channel Switch** *(Keys)* — Jump straight to a pinned text or announcement channel.
- **Server Status** *(Keys)* — Live server icon, online member count badge, and unread message pill; press to open server and clear unreads.
- **Discord Notifications** *(Keys)* — Cycling unread DM/mention sender avatars (5s) with red unread capsule; tap to open active DM or hold `0.55s` (with live progress ring) to clear all.
- **Discord Call Mixer** *(Keys · Dials · Touchscreen)* — Per-participant call volume & mute mixer with speaker cycling, bot filtering, and optional server/channel pinning.

---

## Setup Instructions

### Option A: Official Discord Desktop (Local IPC)

1. Open the [Discord Developer Portal](https://discord.com/developers/applications) and create an application (e.g., `Ballista Discord`).
2. Under **OAuth2**, add Redirect URI `http://localhost:9000` and click **Save Changes**.
3. Open **Ballista → Plugin Settings → Discord**, keep **Discord Client Mode** on **Official Discord (Local IPC)**, paste your **Client ID** & **Client Secret**, click **Save & Reconnect**, and click **Authorize**.

### Option B: Vesktop, Equibop, Legcord, ArmCord & Discord Web (DevTools Bridge — Zero OAuth / Zero Client Build)

Third-party web-wrapper clients use `arRPC` (Rich Presence only) and do not expose Discord's proprietary voice/channel RPC server. Ballista bypasses this cleanly with a built-in localhost Chrome DevTools bridge that gives you **100% of all 12 Discord actions** (Mute, Deafen, Input/Output Volume dials, Camera, Screen Share, Call Mixer, Speaking rings, Channel switching, Soundboard, Server Status, and Notifications) with **no Discord Developer Portal app or OAuth2 needed**.

#### Step 1: Launch your third-party client with `--remote-debugging-port=9222`

- **Native Vesktop** (terminal test):
  ```bash
  vesktop --remote-debugging-port=9222
  ```
- **Flatpak Vesktop** (terminal test):
  ```bash
  flatpak run dev.vencord.Vesktop --remote-debugging-port=9222
  ```
- **Equibop / Legcord / ArmCord**:
  ```bash
  equibop --remote-debugging-port=9222   # or legcord / armcord
  ```

#### Step 2 (Optional): Make it automatic when clicking your desktop launcher icon

Copy the client's `.desktop` entry into `~/.local/share/applications/` and append `--remote-debugging-port=9222` to its `Exec=` line so it always launches with the bridge enabled:

- **Native Vesktop example**:
  ```bash
  cp /usr/share/applications/vesktop.desktop ~/.local/share/applications/vesktop.desktop
  sed -i 's|^Exec=\(.*\)|Exec=\1 --remote-debugging-port=9222|' ~/.local/share/applications/vesktop.desktop
  ```
- **Flatpak Vesktop example**:
  ```bash
  cp /var/lib/flatpak/exports/share/applications/dev.vencord.Vesktop.desktop ~/.local/share/applications/dev.vencord.Vesktop.desktop
  sed -i 's|@@u %U @@|--remote-debugging-port=9222 @@u %U @@|' ~/.local/share/applications/dev.vencord.Vesktop.desktop
  ```
  *(Quit Vesktop completely from the system tray and reopen it after editing the launcher.)*

#### Step 3: Switch Ballista Discord to DevTools Bridge mode

1. Open **Ballista → Plugin Settings → Discord**.
2. Change **Discord Client Mode** to **Vesktop / Third-Party (DevTools Bridge)**.
3. Confirm **DevTools Port** is `9222` (matching your launch flag) and click **Connect Now**.
4. **Connection Status** will immediately switch to `Connected (Vesktop / Vencord (CDP)) as <Your Name>`!

### Option C: Vencord / Equicord Companion Plugin (`BallistaRPC` — No Launch Flags)

Prefer connecting without `--remote-debugging-port`? Install the bundled [`BallistaRPC`](companions/vencord-ballista-rpc/README.md) companion plugin in Vencord or Equicord (also included inside your installed plugin folder at `~/.local/share/ballista/plugins/com_oparada_BallistaDiscord/companions/vencord-ballista-rpc/`):

1. Copy `companions/vencord-ballista-rpc` into your Vencord or Equicord `src/userplugins/ballistaRpc/` folder and rebuild (`pnpm build`).
2. In Vesktop / Equibop → **Settings → Vencord/Equicord → Plugins**, enable **BallistaRPC**.
3. Open **Ballista → Plugin Settings → Discord**, switch **Discord Client Mode** to **Vencord / Equicord Plugin (BallistaRPC)**, and confirm **WebSocket Bridge Port** (`6469` by default) and optional **Auth Token** match.

> **Note on Official Discord + Vencord**: If you inject Vencord into the **official Discord desktop app**, continue using **Option A (Official Discord Local IPC)** — native IPC works out of the box! Options B and C are specifically for web-wrapper clients like Vesktop, Equibop, Legcord, and ArmCord.

---

## Building & Packaging

```bash
chmod +x build-package.sh
./build-package.sh
```

Generates the release package at `dist/Ballista-Discord-v<version>-linux-<arch>.zip`.
