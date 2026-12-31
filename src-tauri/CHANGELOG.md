# Changelog

## [1.2.6](https://github.com/shoootyou/stay-awake/compare/v1.2.5...v1.2.6) (2026-12-31)


### Bug Fixes

* **linux:** keep the screen unlocked on GNOME while the engine is active ([#101](https://github.com/shoootyou/stay-awake/issues/101)) ([3ce789d](https://github.com/shoootyou/stay-awake/commit/3ce789d4ad966d8226428b4716a5644540afe533))

## [1.2.5](https://github.com/shoootyou/stay-awake/compare/v1.2.4...v1.2.5) (2026-12-30)


### Bug Fixes

* **deps:** close three zbus D-Bus advisories and update every dependency ([#98](https://github.com/shoootyou/stay-awake/issues/98)) ([4755f0a](https://github.com/shoootyou/stay-awake/commit/4755f0abfbdc8cea471df6f2a18957d08883c27c))

## [1.2.4](https://github.com/shoootyou/stay-awake/compare/v1.2.3...v1.2.4) (2026-12-19)


### Bug Fixes

* **release:** split build from upload, drop the updater and Windows, mark the cask arm64 ([5eff3db](https://github.com/shoootyou/stay-awake/commit/5eff3db9836e9ee98305cfa06329378dfc7851a9))

## [1.2.3](https://github.com/shoootyou/stay-awake/compare/v1.2.2...v1.2.3) (2026-12-18)


### Bug Fixes

* **deps:** update every dependency and release with the personal release App ([d53ba8f](https://github.com/shoootyou/stay-awake/commit/d53ba8f84c59c3dbcb6d93764b8ed3abfc27627a))

## [1.2.2](https://github.com/shoootyou/stay-awake/compare/v1.2.1...v1.2.2) (2026-12-06)


### Bug Fixes

* **deps:** update every dependency to its newest release and split the Rust modules by job ([6fdb1bb](https://github.com/shoootyou/stay-awake/commit/6fdb1bb3220986aa690bd8835a9f186b5d0187a1))

## [1.2.1](https://github.com/shoootyou/stay-awake/compare/v1.2.0...v1.2.1) (2026-11-06)


### Bug Fixes

* **ci:** add workflow permission and release trigger checks ([e06b344](https://github.com/shoootyou/stay-awake/commit/e06b344a53177876b6c324a0552723d48611c2f4))
* **ci:** limit github token permissions in workflows and remove the manual release dispatch ([e06b344](https://github.com/shoootyou/stay-awake/commit/e06b344a53177876b6c324a0552723d48611c2f4))
* **deps:** refresh compatible lockfile entries ([e06b344](https://github.com/shoootyou/stay-awake/commit/e06b344a53177876b6c324a0552723d48611c2f4))

## [1.2.0](https://github.com/shoootyou/stay-awake/compare/v1.1.0...v1.2.0) (2026-11-06)


### Features

* **icons:** replace the icon font with local phosphor svg icons ([d0e2ef2](https://github.com/shoootyou/stay-awake/commit/d0e2ef2160efe671dfe7957d7d7f2325c9bbb2c8))
* **macos:** activate settings and about windows in front ([d0e2ef2](https://github.com/shoootyou/stay-awake/commit/d0e2ef2160efe671dfe7957d7d7f2325c9bbb2c8))
* **schedule:** automate engine lifecycle for scheduled windows in manual and always on modes ([d0e2ef2](https://github.com/shoootyou/stay-awake/commit/d0e2ef2160efe671dfe7957d7d7f2325c9bbb2c8))
* **settings:** reorder settings and clarify the schedule behavior in wifi mode ([d0e2ef2](https://github.com/shoootyou/stay-awake/commit/d0e2ef2160efe671dfe7957d7d7f2325c9bbb2c8))
* **tray:** show five lifecycle states with dimmed icons and click guidance ([d0e2ef2](https://github.com/shoootyou/stay-awake/commit/d0e2ef2160efe671dfe7957d7d7f2325c9bbb2c8))


### Bug Fixes

* **codeql:** safely strip html comments in source checks ([d0e2ef2](https://github.com/shoootyou/stay-awake/commit/d0e2ef2160efe671dfe7957d7d7f2325c9bbb2c8))
* **config:** restrict configuration directory and file permissions ([d0e2ef2](https://github.com/shoootyou/stay-awake/commit/d0e2ef2160efe671dfe7957d7d7f2325c9bbb2c8))

## [1.1.0](https://github.com/shoootyou/stay-awake/compare/v1.0.1...v1.1.0) (2026-11-03)


### Features

* **linux:** add Linux platform support with NetworkManager WiFi mode and xdotool accessibility checks ([10cb6f2](https://github.com/shoootyou/stay-awake/commit/10cb6f2838b4775cda726f8f4154f0e42decab8d))
* **release:** build the Linux deb in parallel with the macOS dmg ([10cb6f2](https://github.com/shoootyou/stay-awake/commit/10cb6f2838b4775cda726f8f4154f0e42decab8d))


### Bug Fixes

* **linux:** move the mouse with absolute xdotool calls so jiggling works under XWayland ([10cb6f2](https://github.com/shoootyou/stay-awake/commit/10cb6f2838b4775cda726f8f4154f0e42decab8d))
* **wifi:** fall back to polling when the NetworkManager monitor disconnects ([10cb6f2](https://github.com/shoootyou/stay-awake/commit/10cb6f2838b4775cda726f8f4154f0e42decab8d))

## [1.0.1](https://github.com/shoootyou/stay-awake/compare/v1.0.0...v1.0.1) (2026-05-25)


### Bug Fixes

* **deps:** bump multiple dependencies for v1.0.1 ([#43](https://github.com/shoootyou/stay-awake/issues/43)) ([4eca2dc](https://github.com/shoootyou/stay-awake/commit/4eca2dc290b31469af6b7d4ed045c10315feb2f3))

## [1.0.0](https://github.com/shoootyou/stay-awake/compare/v0.6.1...v1.0.0) (2026-05-24)


### ⚠ BREAKING CHANGES

* **release:** First stable public release. Bumping to 1.0.0 to signal API/UX stability commitment going forward.

### Features

* **release:** prepare Stay Awake for public v1.0.0 release ([#27](https://github.com/shoootyou/stay-awake/issues/27)) ([e2b769b](https://github.com/shoootyou/stay-awake/commit/e2b769baeb5e0922ce7910856e2d183b8a2996f8))

## [0.6.0](https://github.com/shoootyou/stay-awake/compare/v0.5.1...v0.6.0) (2026-05-22)


### Features

* **modes:** add WiFi as first-class AppMode, auto location request, dep cleanup ([#21](https://github.com/shoootyou/stay-awake/issues/21)) ([06a6d71](https://github.com/shoootyou/stay-awake/commit/06a6d7153b3e2d11bcdbd9117a311afbaca4dd22))

## [0.5.1](https://github.com/shoootyou/stay-awake/compare/v0.5.0...v0.5.1) (2026-05-22)


### Bug Fixes

* **engine:** v0.6 — mode-aware startup, WiFi/AlwaysOn guard, location guard, accessibility recheck ([#19](https://github.com/shoootyou/stay-awake/issues/19)) ([22426c5](https://github.com/shoootyou/stay-awake/commit/22426c51f5b7c5b3d1da2ce521128529810e4f02))

## [0.5.0](https://github.com/shoootyou/stay-awake/compare/v0.4.1...v0.5.0) (2026-05-22)


### Features

* initial implementation — No Sleep Please v0.1.0 ([#1](https://github.com/shoootyou/stay-awake/issues/1)) ([aabdf0f](https://github.com/shoootyou/stay-awake/commit/aabdf0fd5ab2e6089a1d14f071a24335e2817b27))
* rebrand from No Sleep Please to Stay Awake ([#11](https://github.com/shoootyou/stay-awake/issues/11)) ([0ed9045](https://github.com/shoootyou/stay-awake/commit/0ed9045c2db983e14c5bc3d967b0a1652ba64909))
* update version to 0.2.0 and enhance CI/CD workflows ([f7d0f25](https://github.com/shoootyou/stay-awake/commit/f7d0f251fc6bf3bfae965bea1e0c6e81a8c393ca))
* **wifi:** WiFi auto-activation — enable app based on connected SSID ([#18](https://github.com/shoootyou/stay-awake/issues/18)) ([53fe0fa](https://github.com/shoootyou/stay-awake/commit/53fe0fa015f1528fe26ed478be6baf1288bc3392))


### Bug Fixes

* add JIT entitlement for macOS hardened runtime ([#10](https://github.com/shoootyou/stay-awake/issues/10)) ([7a7df87](https://github.com/shoootyou/stay-awake/commit/7a7df8757db20c37fadf757ad126444c4dfc3e44))
* security audit — patch CVEs, harden config, CSP, CI/CD ([#7](https://github.com/shoootyou/stay-awake/issues/7)) ([aa71dec](https://github.com/shoootyou/stay-awake/commit/aa71dec2bdf22056b4d219a0a39aa7ad0a883bde))
* switch autostart to AppleScript, update publisher, fix postcss vuln ([#13](https://github.com/shoootyou/stay-awake/issues/13)) ([db19486](https://github.com/shoootyou/stay-awake/commit/db1948694e502138972bb1287d5757b4ab5a1e3b))

## [0.4.1](https://github.com/shoootyou/stay-awake/compare/stay-awake-v0.4.0...stay-awake-v0.4.1) (2026-04-29)


### Bug Fixes

* switch autostart to AppleScript, update publisher, fix postcss vuln ([#13](https://github.com/shoootyou/stay-awake/issues/13)) ([db19486](https://github.com/shoootyou/stay-awake/commit/db1948694e502138972bb1287d5757b4ab5a1e3b))

## [0.4.0](https://github.com/shoootyou/stay-awake/compare/stay-awake-v0.3.1...stay-awake-v0.4.0) (2026-04-29)


### Features

* rebrand from No Sleep Please to Stay Awake ([#11](https://github.com/shoootyou/stay-awake/issues/11)) ([0ed9045](https://github.com/shoootyou/stay-awake/commit/0ed9045c2db983e14c5bc3d967b0a1652ba64909))

## [0.4.0] — Unreleased

### Features

* **Rebrand**: renamed from "No Sleep Please" to "Stay Awake" to avoid MDM name-based blocklists

---

_Historical entries below reference the former `non-sleep-please` repository._

## [0.3.0](https://github.com/shoootyou/non-sleep-please/compare/non-sleep-v0.2.0...non-sleep-v0.3.0) (2026-04-06)


### Features

* initial implementation — No Sleep Please v0.1.0 ([#1](https://github.com/shoootyou/non-sleep-please/issues/1)) ([aabdf0f](https://github.com/shoootyou/non-sleep-please/commit/aabdf0fd5ab2e6089a1d14f071a24335e2817b27))
* update version to 0.2.0 and enhance CI/CD workflows ([f7d0f25](https://github.com/shoootyou/non-sleep-please/commit/f7d0f251fc6bf3bfae965bea1e0c6e81a8c393ca))

## [0.2.0](https://github.com/shoootyou/non-sleep-please/compare/non-sleep-v0.1.0...non-sleep-v0.2.0) (2026-04-06)


### Features

* initial implementation — No Sleep Please v0.1.0 ([#1](https://github.com/shoootyou/non-sleep-please/issues/1)) ([aabdf0f](https://github.com/shoootyou/non-sleep-please/commit/aabdf0fd5ab2e6089a1d14f071a24335e2817b27))


### Bug Fixes

* CI pipeline — Tauri build + cargo audit ([#2](https://github.com/shoootyou/non-sleep-please/issues/2)) ([de1e850](https://github.com/shoootyou/non-sleep-please/commit/de1e85008e59db223d63ef0510e43eec9b1eff26))
