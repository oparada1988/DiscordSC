# Ballista-Discord Version 2.2.2 Changelog

### Official Discord IPC Re-Authorize Fix
* **Clean Re-Authorization**: Clicking **Re-Authorize** while already authenticated now opens a fresh unauthenticated IPC session before sending `AUTHORIZE`, fixing Discord's `"Already authenticated"` rejection so users can cleanly grant updated OAuth scopes (including `guilds`).

---

# Ballista-Discord Version 2.2.1 Changelog

### Server Status & Vesktop Reliability Fixes
* **Accurate Live Online Member Counts**: Vesktop/CDP and BallistaRPC now resolve online counts via `GuildMemberCountStore`, a rate-limited `?with_counts=true` REST lookup (cached 60s, 429 backoff), `PresenceStore`, and voice-state fallbacks. Official IPC adds the `guilds` OAuth scope with a 60s batched `@me/guilds?with_counts=true` fallback for servers with the public widget disabled (re-authorize once after updating).
* **Mentions-Only Unread Badge**: The red Server Status pill now shows real @mentions by default and respects muted servers/channels. A new **Include Unread Channels** toggle optionally adds unmuted unread channels. Counts now clear back to `0` correctly (removed the one-way ratchet and stale persisted values).
* **Server Icons Appear Reliably**: Keys now re-render as soon as a server icon, avatar, or emoji finishes downloading; Discord CDN `.webp`/`.gif` URLs are normalized to PNG and validated before caching.
* **Post-Boot Vesktop Recovery**: Fixed the bridge staying stuck at `user=none guilds=0` after reboot — it now re-hydrates on `CONNECTION_OPEN` / `CACHE_LOADED`, boot retries, and the 12s heartbeat.
* **In-App Server Navigation**: Pressing Server Status on Vesktop/CDP/BallistaRPC navigates inside the client; tracked servers refresh stats every 45s.

---

# DiscordSC Version 1.2.3 Changelog

### Version 1.2.3 Improvements
* **New Soundboard Action (`SoundboardAction`)**: Added an action that lets users select a Discord server and soundboard sound, then trigger that sound in their current voice channel directly from StreamController.
* **Discord IPC Extensions**: Added `GET_SOUNDBOARD_SOUNDS` and `PLAY_SOUNDBOARD_SOUND` (with `SEND_SOUNDBOARD_SOUND` fallback) helper methods to the local Discord RPC client for broader compatibility.
* **Soundboard Offline/Unsupported States**: Added disconnected and unsupported UX states so action configuration and key labels remain clear when Discord RPC does not expose soundboard endpoints.

---

# DiscordSC Version 1.2.2 Changelog

### Version 1.2.2 Improvements
* **Disconnected Status Label Uniformity**: All 6 plugin actions now uniformly display "Disconnected" on their bottom label when Discord is not running or disconnected.
* **Server Name Hiding on Channel Actions**: `VoiceChannelAction` and `TextChannelAction` now hide top label server names when Discord is disconnected.

---

# DiscordSC Version 1.2.1 Changelog

### Version 1.2.1 Improvements
* **Input Mode Action (`InputModeAction`)**: Updated to strictly change Discord's voice input setting between Push to Talk (`PUSH_TO_TALK`) and Voice Activity (`VOICE_ACTIVITY`) without altering microphone mute state.
* **Push to Talk Action (`PushToTalkAction`)**: Updated to mute microphone by default when idle, unmuting on key hold down to speak and re-muting upon release.

---

# DiscordSC Version 1.2.0 Changelog

Version 1.2.0 is a major release for DiscordSC. This update introduces brand-new interactive actions, real-time server presence tracking, Wayland and Flatpak compatibility improvements, dynamic badge scaling for large user counts, and status labels across all actions.

---

### New Features & Major Actions

1. **Notification Action (`NotificationAction`)**:
   * **DM Sender Profiles**: Displays circular profile pictures of senders with pending unread DMs, cycling every 5 seconds.
   * **Unread Counter**: Displays a top-center red badge showing the total number of unread DM messages across all senders.
   * **Direct Thread Opening**: Pressing the key launches Discord straight into the active sender's specific DM thread (`discord:///channels/@me/{channel_id}`) and removes seen senders individually as their threads are viewed.
   * **Disk State Persistence**: Pending notifications remain saved across StreamController and Discord restarts via local cache (`unread_state.json`).

2. **Server Status Action (`ServerStatusAction`)**:
   * **Live Active User Presence**: Combines Discord's Guild Widget API (`widget.json`) and local IPC events to track active online member counts (`online`, `idle`, `dnd`) without requiring bot tokens.
   * **Dynamic Badge Scaling**: Automatically selects badge assets based on server size to prevent text from overlapping the user icon:
     * Under 100 users: Compact badge (`user_count_badge.png`)
     * 100 to 999 users: Medium badge (`user_count_over_100.png`)
     * 1000+ users: Wide badge (`user_count_over_1000.png`)
   * **Server Channel Unreads**: Displays a top-right red pill counter aggregating pending unread messages and mentions across all channels in the selected server.
   * **Server Dropdown & Display Options**: Includes a server dropdown defaulting to "Select a Server..." and a toggle switch to show or hide the server icon.
   * **Direct Server Launch**: Pressing the key opens Discord directly to the selected server (`discord:///channels/{guild_id}`).

3. **Input Mode Action (`InputModeAction`)**:
   * **Input Mode Toggle**: Toggles Discord voice input mode directly between Push to Talk (`PUSH_TO_TALK`) and Voice Activity (`VOICE_ACTIVITY`).
   * **Real-time Event Sync**: Listens to `VOICE_SETTINGS_UPDATE` events so key icons update immediately if input mode is changed inside Discord settings.
   * **Status Label**: Displays the active input mode ("Push To Talk" or "Voice Activity") using a default 12px font size.

4. **Push to Talk Action (`PushToTalkAction`)**:
   * **Hold-to-Speak Engine**: Holding down the button unmutes the mic over IPC and displays a green talking icon (`push-to-talk-talking.png`). Releasing the button mutes the mic and restores the blue idle PTT icon (`push_to_talk.png`).
   * **Wayland & Flatpak Support**: Uses direct IPC commands to bypass Wayland display server keybind limitations and Flatpak sandbox restrictions.

---

### Quality of Life & Status Labels

* **Mute Action (`MuteAction`)**: Added bottom labels displaying "mute" when muted and "unmute" when active, using a default 12px font size.
* **Deafen Action (`DeafenAction`)**: Added bottom labels displaying "deafen" when deafened and "undeafen" when active, using a default 12px font size.
* **Label Permission Management**: Action initialization explicitly claims bottom label control permissions (`index 2`) so status labels render reliably on all StreamDeck devices.
* **Disconnected State Assets**: Added dedicated dark/grey disconnected icons across all actions for when Discord is offline or closed.
