import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { parse } from "yaml";

const workflow = fileURLToPath(new URL("../.github/workflows/distribute.yml", import.meta.url));
const { steps } = parse(readFileSync(workflow, "utf8")).jobs["update-homebrew"];
const release = "https://github.com/shoootyou/stay-awake/releases/download/v9.8.7/Stay.Awake_9.8.7";
const sha256 = (text) => createHash("sha256").update(text).digest("hex");
const checksums = {
  macos: sha256(`${release}_aarch64.dmg`),
  linux: sha256(`${release}_amd64.deb`),
};

// Runs the steps that download and render, as the runner does (`bash -e`). The stub curl writes the
// URL it was asked for as the file, so each checksum tells which file it was taken from.
const renderCask = () => {
  const dir = mkdtempSync(join(tmpdir(), "cask-render-"));
  try {
    writeFileSync(
      join(dir, "curl"),
      '#!/bin/bash\nfor arg; do case "$arg" in https://*) url=$arg ;; esac; done\nprintf %s "$url" > "${@: -1}"\n',
      { mode: 0o755 },
    );
    const githubEnv = join(dir, "github-env");
    const env = {
      PATH: `${dir}${delimiter}${process.env.PATH}`,
      GH_TOKEN: "unused",
      GITHUB_ENV: githubEnv,
      REPO: "shoootyou/stay-awake",
      RUNNER_TEMP: dir,
      TAG_OUT: "v9.8.7",
      VERSION_OUT: "9.8.7",
    };
    const run = (name) => {
      const step = steps.find((candidate) => candidate.name === name);
      assert.ok(step, `step "${name}"`);
      execFileSync("bash", ["-e", "-c", step.run], { cwd: dir, env, stdio: "pipe" });
    };

    run("Download the release files and compute their checksums");
    for (const line of readFileSync(githubEnv, "utf8").trim().split("\n")) {
      const [, name, value] = line.match(/^(\w+)=(.*)$/);
      env[name] = value;
    }
    run("Render the cask");
    return readFileSync(join(dir, "stay-awake.rb"), "utf8");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
};

const cask = renderCask();
const block = (name) => {
  const found = cask.match(new RegExp(`^  ${name} do\\n([^]*?)^  end$`, "m"));
  assert.ok(found, `${name} block`);
  return found[1];
};
const matches = (text, pattern) => [...text.matchAll(pattern)].map(([, value]) => value);

test("writes the version and the checksum of each file under its own key", () => {
  assert.match(cask, /^  version "9\.8\.7"$/m);
  assert.deepEqual(matches(cask, /^.*\barm: +"([^"]*)"/gm), [checksums.macos], "arm is the dmg");
  assert.deepEqual(matches(cask, /^.*\bx86_64_linux: +"([^"]*)"/gm), [checksums.linux], "x86_64_linux is the deb");
});

test("downloads the dmg on macOS and the deb on Linux", () => {
  const url = "https://github.com/shoootyou/stay-awake/releases/download/v#{version}/Stay.Awake_#{version}";
  assert.deepEqual(matches(block("on_macos"), /^ *url "(.*)"$/gm), [`${url}_aarch64.dmg`]);
  assert.deepEqual(matches(block("on_linux"), /^ *url "(.*)"$/gm), [`${url}_amd64.deb`]);
});

test("refuses any other architecture on each platform", () => {
  assert.deepEqual(matches(block("on_macos"), /^ *depends_on arch: (.*)$/gm), [":arm64"]);
  assert.deepEqual(matches(block("on_linux"), /^ *depends_on arch: (.*)$/gm), [":x86_64"]);
});

test("moves the Linux executable into the prefix instead of linking it", () => {
  assert.match(
    block("on_linux"),
    /^    artifact "usr\/bin\/stay-awake", target: "#\{HOMEBREW_PREFIX\}\/bin\/stay-awake"$/m,
  );
  assert.doesNotMatch(cask, /^ *binary\b/m);
});

test("keeps Homebrew's own placeholders through the shell", () => {
  assert.deepEqual(
    matches(cask, /(\{\{\w*\}\})/g).toSorted(),
    [
      ...Array(2).fill("{{HOMEBREW_PREFIX}}"),
      ...Array(5).fill("{{staged_path}}"),
      ...Array(2).fill("{{version}}"),
    ],
  );
  assert.deepEqual(
    matches(cask, /(#\{\w*\})/g).toSorted(),
    ["#{HOMEBREW_PREFIX}", ...Array(4).fill("#{version}")],
  );
});

test("unpacks the deb with the system's dpkg-deb, or with Homebrew's when there is none", () => {
  const linux = block("on_linux");
  const unpackWith = (condition) => matches(
    linux,
    new RegExp(`^ *${condition} "/usr/bin/dpkg-deb" do\\n *run "([^"]*)"`, "gm"),
  );
  assert.deepEqual(unpackWith("if_path_exists"), ["/usr/bin/dpkg-deb"]);
  assert.deepEqual(unpackWith("unless_path_exists"), ["{{HOMEBREW_PREFIX}}/opt/dpkg/bin/dpkg-deb"]);
  assert.match(linux, /^ *depends_on formula: "dpkg" unless File\.executable\?\("\/usr\/bin\/dpkg-deb"\)$/m);
});

test("points the Linux menu entry at absolute paths", () => {
  const linux = block("on_linux");
  assert.match(linux, /"Exec=stay-awake",\n *"Exec=\{\{HOMEBREW_PREFIX\}\}\/bin\/stay-awake"$/m);
  assert.match(linux, /"Icon=stay-awake",\n *"Icon=\{\{staged_path\}\}\/usr\/share\/icons\/[^"]*\/stay-awake\.png"$/m);
});

test("zaps the settings on each platform and the login entry on Linux", () => {
  const zapped = (name) => matches(block(name).match(/zap trash: \[([^]*?)\]/)[1], /"([^"]*)"/g);
  assert.ok(zapped("on_macos").includes("~/Library/Application Support/stay-awake"));
  assert.deepEqual(zapped("on_linux"), ["~/.config/autostart/Stay Awake.desktop", "~/.config/stay-awake"]);
});

test("names the system packages on Linux only", () => {
  const [, caveats] = block("on_linux").match(/^ *caveats <<~CAVEATS$([^]*?)^ *CAVEATS$/m);
  assert.deepEqual(matches(caveats, /apt install (.*)$/gm), [
    "libwebkit2gtk-4.1-0 libgtk-3-0 libayatana-appindicator3-1 xdotool",
  ]);
  assert.deepEqual(matches(caveats, /dnf install (.*)$/gm), [
    "webkit2gtk4.1 gtk3 libayatana-appindicator-gtk3 xdotool",
  ]);
  assert.doesNotMatch(block("on_macos"), /caveats/);
  assert.equal(matches(cask, /^ *(caveats)\b/gm).length, 1);
});
