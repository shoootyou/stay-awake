# Contributing to Stay Awake

This guide covers local setup, checks, and contribution conventions.

## Development Prerequisites

Stay Awake supports macOS and Linux.

- Rust `1.101.0`, pinned in `rust-toolchain.toml`
- Node.js 26, matching CI
- Tauri CLI: `cargo install tauri-cli`

### Linux system dependencies

On Ubuntu or Debian, install the Linux build dependencies:

```sh
sudo apt-get update
sudo apt-get install -y build-essential libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf
```

This package list comes from `scripts/install-linux-dependencies.sh`, used by CI and release builds.

Runtime notes for Linux users/contributors testing the app:

- NetworkManager is required for WiFi mode.
- `xdotool` is recommended for mouse-jiggle modes. `Power Only` works without it.
- Stay Awake does not update itself. A Homebrew install is updated with `brew upgrade`, a `.deb` install by installing the new `.deb`.

## Run checks locally

Run the Rust checks from `src-tauri`:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

Run the release-workflow contract tests from the repository root:

```sh
npm ci && npm test
```

## Pull request checks

CI runs on pull requests to `main` and on nothing else. Besides the commands above it:

- runs `cargo test` on macOS and Linux, and Clippy on both: Linux in `Rust: Fmt & Clippy`, macOS in
  `Build: macos-26`;
- builds the release bundles without signing or notarization (the `Bundle` jobs): `.app` and `.dmg`
  on macOS, `.deb` on Linux. To repeat it locally:

  ```sh
  npx tauri build --ci --verbose
  ```

  On Linux, set `TAURI_LINUX_AYATANA_APPINDICATOR=true` first, as CI does.

## Icons

Settings icons are inline SVGs from [Phosphor Icons](https://github.com/phosphor-icons/core).
They are regular-weight assets under `src/icons/`, with MIT attribution in
`src/icons/LICENSE`. The old icon font and `@phosphor-icons/web` dependency are
not used.

To add or change a Settings icon:

1. Take the regular SVG from the Phosphor core repository.
2. Add it to `src/icons/`.
3. Inline it where it is used with `aria-hidden="true"` and `focusable="false"`.

The tray uses the original app icon and dims it when the engine is not active. Its menu shows
the current state, a greyed next-click result, and a greyed App Mode line.
Do not regenerate separate state-specific tray PNGs.

## Conventional Commits

All commit messages must follow the
[Conventional Commits](https://www.conventionalcommits.org/) specification:

```
type(scope): description
```

`scope` is optional. Keep the description concise and lowercase.
CI runs `commitlint` for each pull request using `commitlint.config.cjs`.

### Allowed types

| Type       | Purpose                                         |
| ---------- | ----------------------------------------------- |
| `feat`     | A new feature                                   |
| `fix`      | A bug fix                                       |
| `docs`     | Documentation only changes                      |
| `style`    | Code style (formatting, missing semicolons, etc)|
| `refactor` | Code change that neither fixes a bug nor adds a feature |
| `perf`     | Performance improvement                         |
| `test`     | Adding or correcting tests                      |
| `build`    | Changes to the build system or dependencies     |
| `ci`       | Changes to CI configuration files and scripts   |
| `chore`    | Other changes that don't modify src or test files|
| `revert`   | Reverts a previous commit                       |

### Examples

```
feat: add scheduling feature
fix: resolve tray icon flicker
docs: update README installation section
refactor(jiggler): simplify movement pattern logic
ci: add commitlint job to CI workflow
chore: bump dependencies
```

### Breaking changes

Append `!` after the type/scope or add a `BREAKING CHANGE:` footer:

```
feat!: redesign configuration file format
```

## Versioning

This project uses semantic versioning. Version bumps are determined automatically from commit messages:

- `fix:` commits trigger a **patch** bump (0.0.X)
- `feat:` commits trigger a **minor** bump (0.X.0)
- `BREAKING CHANGE` or `!` commits trigger a **major** bump (X.0.0)

Only commits that touch a file under `src-tauri/` count. A change to the frontend, the workflows, the tests or the docs alone opens no release, whatever its type.

Release Please updates the versions in `src-tauri/Cargo.toml`, `src-tauri/tauri.conf.json`, and `package.json`. A release-workflow contract test checks that the frontend and Tauri versions match.

## Releases

Release Please opens the release PR with a token of the project's GitHub App, so CI runs on it. Merging that PR creates the tag and the GitHub release. The release workflow then builds macOS and Linux in parallel with `tauri-apps/tauri-action`. The build jobs only build and hand their files on as artifacts; one job after them attaches the `.dmg` and the `.deb` to the release. If a build fails, the release fails: nothing is attached and the cask is not updated.

The distribution workflow then updates `shoootyou/homebrew-tap` from the macOS `.dmg` and the Linux `.deb`: one cask serves macOS on Apple silicon and Linux on x86_64. It writes the cask through the GitHub contents API with an App token limited to that repository, so the tap is never checked out and no credential stays on the runner.

The App's client ID is the variable `RELEASER_GITHUB_CLIENT_ID` and its private key the secret `RELEASER_GITHUB_PRIVATE_KEY` of the `release` environment, which only `main` can use. Only the Release Please job and the cask job use that environment, and each mints its own short-lived token.

[docs/releasing.md](docs/releasing.md) covers how a release happens, what must exist before a merge and what to do when a run stops.

## Pull Requests

1. Fork and create a feature branch from `main`.
2. Make your changes with conventional commit messages.
3. Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, and `cargo test --locked` in `src-tauri/`, then run `npm test` from the repository root. On Linux, first run `scripts/install-linux-dependencies.sh` from the repository root.
4. Open a PR against `main`. CI will validate your commits automatically.
