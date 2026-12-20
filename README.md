<p align="center"><img src="src-tauri/icons/icon.png" width="120" height="120" alt="Profile Harbor app icon"></p>
<h1 align="center">Profile Harbor</h1>
<p align="center">Manage up to five Firefox profiles on your Mac and see the exit IP and time zone for each one.</p>
<p align="center">
  <img src="https://img.shields.io/badge/macOS-15%2B-334155?style=flat-square" alt="macOS 15+">
  <img src="https://img.shields.io/badge/Mac-Apple_Silicon-21695E?style=flat-square" alt="Apple Silicon">
  <a href="https://github.com/ProvenceJake/profile-sandbox-browser/releases/tag/v0.17.2"><img src="https://img.shields.io/badge/prerelease-v0.17.2-526581?style=flat-square" alt="0.17.2 prerelease"></a>
</p>
<p align="center"><strong>English</strong> · <a href="README.zh-CN.md">简体中文</a></p>
<p align="center"><a href="https://github.com/ProvenceJake/profile-sandbox-browser/releases/download/v0.17.2/Profile-Harbor-0.17.2-mac-arm64.zip"><strong>Download for macOS</strong></a> · <a href="https://github.com/ProvenceJake/profile-sandbox-browser/releases">Releases</a> · <a href="https://github.com/ProvenceJake/profile-sandbox-browser/issues">Report an issue</a></p>

---

Each profile has its own Firefox process, data directory, and proxy connection. When you stop a profile, its last verified exit IP stays visible in the list.

The manager is built with Rust and Tauri 2. Its local WebView interface is in Simplified Chinese. The steps below include the labels you’ll see in the app.

![Profile list with running, stopped and disconnected example profiles](docs/images/profiles.png)

## Install

Requires macOS 15 or later on Apple Silicon. Download the ZIP from the [macOS prerelease](https://github.com/ProvenceJake/profile-sandbox-browser/releases), extract it, and open **Profile Harbor.app**. The 0.17.2 prerelease uses an ad hoc signature and has no Developer ID signature or Apple notarization.

## Use a profile

**Version 0.17.2** prepares the selected locale at creation, on node changes and on first use after a Firefox upgrade. It obtains matching [Mozilla language packs](docs/language-packs.md) through the selected node, verifies the release hash and checks Firefox’s signed, active installation before allowing web traffic. A failed preparation keeps the profile for retry. Manual locale tags must match exactly.

1. Open **Nodes & subscriptions (节点与订阅)**. Add an HTTP or SOCKS5 proxy, import a Clash/Mihomo YAML configuration with a `proxies` list, or enter a subscription URL. YAML imports also support individual nodes using other supported protocols. When you refresh a source, the app matches its nodes by name.
2. In **Profiles (配置文件)**, create a profile and select its node. Automatic mode downloads the DB-IP offline city database on first use and derives the local settings from the exit IP. Manual mode lets you select a language and city time zone, preview the local time, or enter a language tag, time zone, and coordinates. Firefox uses the Mac’s clock and displays local time in the profile’s time zone.
3. Click **Start (启动)**. The manager measures the exit through the selected node and checks it again through an authenticated connection to the same slot. Browser requests remain blocked until verification succeeds. Before opening the proxy to external traffic, the manager checks the full Accept-Language header on both local startup requests and the ordered language list in the page and its worker. It also checks the time zone, preferred language, and default date and number locales. Any mismatch stops startup. The browser’s start page shows the profile name, language, time zone, and local time. Websites still need your permission to access geolocation.
4. Press **⌘F** on the profile list to search by name, exit IP, time zone, or node. Combine terms with spaces. Select **Needs attention (需处理)** to see disconnected profiles and errors. A new automatic profile shows a pending value until its first check. Use **More actions (更多操作)** to switch nodes. Switching closes the profile’s existing connections. If the exit region changes, you can apply the new settings, keep the previous ones, or cancel. Applying a new time zone or language restarts that browser.
5. Close the manager window and reopen it from the menu bar, or use the menu bar to stop all profiles and quit. Choose **More actions → View activity (查看运行记录)** on a profile to see its launches, events, and resource samples. Switching tabs keeps the selected profile.

Firefox uses a fresh data directory inside each Profile Harbor workspace. Existing node bindings and history carry over from the Chrome release. When the Firefox build exposes a different default date or number locale from the profile, startup stops and Activity shows the observed value. An optional fixed exit IP in the profile editor blocks startup or switching when the observed IP differs.

## Storage and isolation

- **Firefox runtime.** The manager uses the installed Firefox by default. Under **Runtime (运行时)** you can download the pinned official Firefox build or switch back to the system installation. The manager verifies the download’s SHA-256 digest, checks Mozilla’s signature before launch, and guards against version downgrades.
- **Profile data.** Duplicating a profile creates an empty browser workspace with the same node and regional settings. Removed profiles go to the recycle directory. Restore or purge them under Runtime. The manager periodically removes entries that have spent seven days there.
- **Credentials and diagnostics.** Subscription URLs and node configurations are stored in macOS Keychain. Metadata and resource samples are stored in SQLite in the app’s data directory. Samples are retained for 30 days. The manager supplies inbound credentials to Mihomo over stdin and removes temporary provider files after loading or refresh.
- **Connections and cleanup.** Each running profile has its own local proxy entry point. The manager closes existing connections when the proxy stops, the route changes, or an exit check fails. The WebView is released when its window closes, and the proxy core shuts down five minutes after the last profile stops. If the manager crashes, native guards stop both the browser and its proxy.
- **Host resources.** Profiles share the Mac’s system fonts and clock. macOS grants camera and microphone permissions to the Firefox application bundle. Version 0.17.2 uses a Unix socket per profile, verifies the connecting Firefox process tree with a kernel audit token, and authenticates each Mihomo slot separately. [Entry isolation validation](docs/isolation-step1.md). See the [desktop validation notes (Chinese)](docs/desktop-0.9.md) for the network tests and their scope.

The Runtime screen lists the managed Firefox network settings. Firefox resolves names through the selected SOCKS route. The manager turns off WebRTC, telemetry uploads, DNS prefetch and speculative connections in each managed profile. Startup blocks if the page reports a WebRTC constructor or omits the check. [Network settings and validation](docs/firefox-network.md)

## Responsiveness and local data

The manager waits for process events and scheduled work. When Firefox and Mihomo are both stopped, the next scheduled task is hourly maintenance. Active profiles still sample resource use every 10 seconds. The UI updates only the displayed measurements and waits until the window is visible before processing background refreshes. Activity uses a separate read-only database connection, so it stays available during a subscription refresh.

The app restricts its data directories to the current user (0700) and database files to 0600. These permissions do not encrypt SQLite or isolate apps running as the same user. Launch history contains exit IPs. Browser credentials and browsing data remain in each Firefox profile. With more than 256 simultaneous handshakes or relays per profile, new connections are closed until capacity is available.

## Build and test

On an Apple Silicon Mac with Xcode Command Line Tools and stable Rust, run the following from the repository root. The packaging script downloads the official Mihomo archive, verifies its pinned digest, and writes the app bundle and release ZIP to `dist/`.

```sh
scripts/package.sh
```

The local integration tests require Node.js 22 or later, an available login keychain, and an installed copy of Firefox. They use temporary profiles, databases, and proxy fixtures. After packaging, run the Firefox integration suite from the repository root.

```sh
HARBOR_TEST_ENGINE="$PWD/dist/Profile Harbor.app/Contents/MacOS/mihomo" node tests/desktop.mjs
```

After packaging, run the local WebKit UI regression and measure the idle manager in a temporary home. The UI test uses simulated IPC with 5,000 nodes. The performance check samples the manager process for 30 seconds and excludes Firefox, the proxy core, and WebKit helper processes.

```sh
swift tests/ui.swift
python3 tests/idle.py "dist/Profile Harbor.app"
```

[Local refactor validation and idle measurements (Chinese)](docs/validation/refactor-macos.md)

[Local isolation test suite and validation scope](docs/isolation-baseline.md)

Version 0.17.2 closes active routes when Mihomo exits. Each running profile rechecks its exit IP within a 60-second budget. Recovery requires the previously verified exit IP and any configured fixed IP to match. [Failure handling and macOS test results](docs/isolation-step2.md)

For a signed and notarized release, run `scripts/package.sh --notarize`. The script requires `MACOS_SIGN_IDENTITY` for the Developer ID identity and `NOTARY_PROFILE` for the notarytool credentials profile. Build files in `.build/` and packages in `dist/` are excluded from Git.

[Third-party components and data](resources/licenses/Attribution.txt) · [Design plan (Chinese)](docs/plan-v1.md) · [Initial isolation tests (Chinese)](docs/m0.md) · [Desktop validation notes (Chinese)](docs/desktop-0.9.md)

[Release notes](CHANGELOG.md) · [Verified isolation boundaries](docs/isolation-boundaries.md)
