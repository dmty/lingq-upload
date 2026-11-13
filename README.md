# lingq-upload

Desktop app that imports audiobooks (EPUB + audio + cover) into [LingQ](https://lingq.com) as language-learning courses. Tauri 2 + Rust + SvelteKit 5 + Bun.

## 30-second orientation

- **What it does:** Parse EPUB → match audio tracks to chapters → strip furigana → carve text per track → transcode to mp3 → upload to LingQ via v3 API. One installable app replacing a pile of one-off Python scripts.
- **Sources:** manual EPUB + audio folder, Calibre libraries, Libation folders, single-file m4b with chapter atoms.
- **Optional transcription:** Whisper via Groq or OpenAI (your own API key) to help match audio to chapters. Off until you opt in.
- **Architecture decisions:** [`docs/architecture/decisions.md`](./docs/architecture/decisions.md) — 27 ADs, evergreen.
- **Diagrams:** [`docs/architecture/diagrams/`](./docs/architecture/diagrams/) — components, import flow, upload states.
- **Specs:** [`docs/specs/`](./docs/specs/) — LingQ API surface, EPUB subset, Calibre OPF, Libation sidecar, m4b chapters, silence detection. Glossary in [`docs/glossary.md`](./docs/glossary.md).

## Install (macOS)

1. Download the latest `lingq-upload_<version>_universal.dmg` from
   [Releases](https://github.com/dmty/lingq-upload/releases).
2. Open the `.dmg` and drag `lingq-upload.app` to `Applications`.
3. Launch from Applications. Builds are signed with a Developer ID and
   notarized by Apple, so Gatekeeper opens them without prompts.
   Future updates install in-place via the in-app updater.

Universal binary (Apple silicon + Intel). Windows and Linux builds are not yet shipped.

## Dev quickstart

```sh
bun install
bun tauri dev
```

Tauri 2 on macOS / Windows / Linux. Bun-only — no npm / pnpm. Rust toolchain via rustup (pinned in `rust-toolchain.toml`). Audio decode / encode is pure Rust (`symphonia` + LAME) — no external binary to install or bundle.

Full toolchain, test / lint commands and gotchas: [`docs/dev-setup.md`](./docs/dev-setup.md).

## Repository map

```
src/                 SvelteKit frontend (Svelte 5 runes, SPA mode)
src-tauri/           Rust backend (crate: lingq_upload_lib, bin: lingq-upload)
e2e/                 Playwright specs (Tauri IPC stubbed)
docs/                Evergreen architecture + specs
scripts/fixtures/    Test fixture generators
static/              Static frontend assets
.github/workflows/   CI, release-please, release bundling, LingQ API canary
```

## End-to-end tests

Playwright lives at the repo root (`playwright.config.ts`, tests under `e2e/`).
Specs run against the Vite frontend with Tauri IPC stubbed. The one live LingQ
flow is gated behind env vars so CI stays green without credentials.

```sh
bun run e2e:setup                                            # once: install Chromium
bun run e2e                                                  # live smoke skipped
LINGQ_LIVE=1 LINGQ_STAGING_KEY=… bun run e2e                 # includes live smoke
```

Playwright boots `bun run dev` via its `webServer` hook; no separate dev
server needed.

## Releasing

Versioning is driven by [release-please](https://github.com/googleapis/release-please)
from conventional commits. Merging its release PR tags and publishes a GitHub
release, which triggers `.github/workflows/release.yml`:

1. Builds a universal macOS bundle with `tauri-action`.
2. Signs the app with the Developer ID certificate and notarizes it via an
   App Store Connect API key.
3. Signs the updater archive and uploads the `.dmg`, `.app.tar.gz`, `.sig`
   and `latest.json` to the release.

Required repository secrets:

| Secret | Purpose |
| --- | --- |
| `TAURI_SIGNING_PRIVATE_KEY`, `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Updater signature; pubkey lives in `src-tauri/tauri.conf.json` |
| `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD` | Base64 Developer ID Application `.p12` and its password |
| `APPLE_SIGNING_IDENTITY`, `APPLE_TEAM_ID` | Codesign identity and team |
| `APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_P8` | App Store Connect API key ID, issuer, `.p8` contents (notarization) |

The `.p12` must use legacy encryption (`openssl pkcs12 -export -legacy`):
macOS `security import` rejects OpenSSL 3's default PBES2/AES p12 with
"MAC verification failed".

## License

MIT.
