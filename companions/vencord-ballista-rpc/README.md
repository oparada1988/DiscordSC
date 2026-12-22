# BallistaRPC — Vencord / Equicord Companion Plugin

Connects **Vesktop**, **Equibop**, **Vencord**, and **Equicord** directly to **Ballista's Discord plugin** over a local loopback WebSocket (`ws://127.0.0.1:6469`) with **zero Discord OAuth2 setup** and **no `--remote-debugging-port` flag** required.

## Supported Ballista Actions (100% Parity)
- **Discord Mute** (Key + Mic Input Volume Dial)
- **Discord Deafen** (Key + Output Volume Dial)
- **Push to Talk** & **Input Mode** toggle
- **Call Mixer** (live participants, speaking rings, per-user volume & local mute)
- **Voice Channel Switch** (Key + Dial Carousel)
- **Text Channel Switch**
- **Server Status** (live unread count & online members)
- **Discord Notifications** (live DMs & mentions)
- **Soundboard Sound** (play clips in active voice channel)

## Installation (Vencord / Equicord Userplugin)

1. Copy the `vencord-ballista-rpc` folder into your Vencord or Equicord `src/userplugins/ballistaRpc/` directory.
2. Build Vencord / Equicord (`pnpm build`) and point Vesktop/Equibop to your local dist (or enable it directly if included in Equicord).
3. In Vesktop / Equibop → **Settings → Vencord/Equicord → Plugins**, enable **BallistaRPC**.
4. In Ballista → **Discord Plugin Settings**:
   - Set **Discord Client Mode** to **Vencord / Equicord Plugin (BallistaRPC)**.
   - Confirm **WebSocket Bridge Port** matches (`6469` by default) and optionally set a shared **Auth Token**.

## Alternative (Zero Build Needed!)
Don't want to compile a Vencord/Equicord userplugin? In Ballista → **Discord Plugin Settings**, choose **Vesktop / Third-Party (DevTools Bridge)** and launch your client with:

```bash
vesktop --remote-debugging-port=9222
```

(Also works with **Equibop**, **Legcord**, **ArmCord**, and Chromium Discord Web!)
