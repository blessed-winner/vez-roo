# Video detection and troubleshooting

The current packaged Chrome extension is version 0.4.0 at `artifacts/milestone4.6/package/extension/`. Build it with `.\tools\windows\vezru.ps1 -Action Build`. To preserve an existing unpacked extension ID, copy the package into the same loaded directory and use Chrome's **Reload** button; see the reversible owner instructions in [README](../README.md#milestone-46-owner-upgrade).

The manifest retains native messaging, context menus, local storage, tabs, windows, and scripting for the existing engine and UI. It requests HTTP and HTTPS host access for automatic document injection. `clipboardWrite` is used only after the user chooses **Copy path** in Folders. No cookie, history, webRequest, file, or incognito permission is requested.

## Website access

Vezru requests HTTP and HTTPS website access in its manifest so the detector can start when an eligible page opens. Chrome still controls whether Vezru may run on each site. If site access is set to **On click** or withheld by policy, open Chrome's site access control, allow Vezru for that site, and refresh the already-open page once. Vezru does not prompt separately for each website and does not change Chrome's controls.

The content script asks the local extension worker for its current policy before inspecting the document. Detection then checks the global preference, Chrome's access decision and the exact hostname exclusion list. Detection is local: Vezru reads video element/source metadata and never reads cookies or browsing history, fetches page resources for detection, or sends page contents to a service. HTTP(S) access is broader than the former per-site opt-in and will be listed in Chrome's extension permission review.

## Settings

- **Detect videos automatically** is on for a fresh install. Turning it off stops active detectors and removes their overlays. Existing downloads are not interrupted.
- **Show download button on videos** and **List videos in popup** are separate presentation preferences.
- The toolbar popup can pause detection for its current hostname. Settings → **Excluded sites** lists exact lower-case hostnames; `example.com` and `www.example.com` are separate entries.
- A saved `videoEnabled: false` remains off after upgrade. Missing preference keys use the fresh-install defaults. The old site opt-in list and persisted `vezru-video-*` registrations are removed during migration.
- Video diagnostics are off by default. The Settings disclosure shows the Windows host and extension versions, reconnect action and diagnostics switch.

## What is detected

Vezru inspects HTML5 players after its worker approves the document. It observes inserted/reused players, source changes, media lifecycle events, scrolling/resizing, open shadow roots, route changes and permitted frame documents. It does not poll or inspect video frames.

- A direct source with supported HTTP(S) media metadata can be reviewed through Vezru's existing New download form.
- A player without a current source is shown as waiting when the popup can see it.
- Blob/MediaSource, HLS, DASH, live, protected and unsupported sources are not submitted as direct files. They are reported as unavailable for direct download when the page exposes enough player information.
- A floating control appears on an eligible visible player even when no direct source is available. Supported direct sources use the download arrow and open the existing Vezru review form; queue submission still requires the user to press **Start download** or **Add to queue**. Browser streams and unsupported media use an informational control and are never submitted as a file URL.

This patch does not extract HLS/DASH segments or download from protected services. A site that exposes no HTML5 player/source cannot be detected by this mechanism.

## Diagnostics

Open the Vezru service worker from `chrome://extensions` → Vezru → **service worker**, and open DevTools on the webpage. With Settings → **Connection & diagnostics** expanded, enable **Video diagnostics**. The webpage console shows `[Vezru video]` events for injection, classification and overlay visibility. The worker console reports concise command failures. Diagnostics omit complete media URLs, query strings, credentials and page contents. Turn diagnostics off after troubleshooting.

If detection does not start, first check Chrome's site access control. If Vezru was updated while a page was already open, the extension attempts to inject the new detector when Chrome allows it; if Chrome withheld the page, grant access and refresh that page once. Video discovery is automatic; the popup has no manual scan command.

## Checks

`node tools/visual/video-detection.test.mjs` exercises synthetic local player fixtures. `./tools/windows/vezru.ps1 -Action Build` creates `artifacts/milestone3/package/extension`, the directory intended for Load unpacked. `node tools/visual/extension-smoke.mjs` loads that package into a disposable Chrome profile. Browser fixtures do not prove behavior on a commercial site's player or test a real Chrome permission choice; owner acceptance should use a disposable browser profile.
