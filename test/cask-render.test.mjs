import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { parse } from "yaml";

const workflow = fileURLToPath(new URL("../.github/workflows/distribute.yml", import.meta.url));
const { steps } = parse(readFileSync(workflow, "utf8")).jobs["update-homebrew"];
const checksums = { macos: "a".repeat(64), linux: "b".repeat(64) };
const script = (name) => {
  const step = steps.find((candidate) => candidate.name === name);
  assert.ok(step, `step "${name}"`);
  return step.run;
};

// Runs the step as the runner does (`bash -e`), with the checksums in the environment, where the
// step before it leaves them.
const renderCask = () => {
  const dir = mkdtempSync(join(tmpdir(), "cask-render-"));
  try {
    execFileSync("bash", ["-e", "-c", script("Render the cask")], {
      cwd: dir,
      env: {
        PATH: process.env.PATH,
        LINUX_SHA256: checksums.linux,
        MACOS_SHA256: checksums.macos,
        REPO: "shoootyou/stay-awake",
        RUNNER_TEMP: dir,
        VERSION_OUT: "9.8.7",
      },
      stdio: "pipe",
    });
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

test("follows the redirect of each download, fails on an error, and hashes the file it wrote", () => {
  const lines = script("Download the release files and compute their checksums").split("\n");
  const downloads = lines.filter((line) => /\bcurl\b/.test(line)).map((line) => {
    const [, flags, suffix, file] = line.match(/^curl -(\w+) .*"\$\{BASE_URL\}(\S+)" -o (\S+)$/) ?? [];
    for (const flag of "fSL") assert.ok(flags?.includes(flag), `-${flag} in: ${line}`);
    return [file, suffix];
  });
  const hashed = lines.flatMap((line) => {
    const [, name, file] = line.match(/^(\w+)=\$\(shasum -a 256 (\S+) \|/) ?? [];
    return name ? [[name, file]] : [];
  });

  assert.deepEqual(downloads, [["stay-awake.dmg", "_aarch64.dmg"], ["stay-awake.deb", "_amd64.deb"]]);
  assert.deepEqual(hashed, [["MACOS_SHA256", "stay-awake.dmg"], ["LINUX_SHA256", "stay-awake.deb"]]);
  for (const [name] of hashed) {
    assert.ok(lines.includes(`echo "${name}=\${${name}}" >> "$GITHUB_ENV"`), `${name} reaches the next step`);
  }
});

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
    new RegExp(`^ *${condition} "/usr/bin/dpkg-deb" do\\n *run (.*,\\n *args: .*)$`, "gm"),
  ).map((run) => run.replace(/\n */, " "));
  const args = 'args: ["--extract", "{{staged_path}}/Stay.Awake_{{version}}_amd64.deb", "{{staged_path}}"]';
  assert.deepEqual(unpackWith("if_path_exists"), [`"/usr/bin/dpkg-deb", ${args}`]);
  assert.deepEqual(unpackWith("unless_path_exists"), [`"{{HOMEBREW_PREFIX}}/opt/dpkg/bin/dpkg-deb", ${args}`]);
  assert.match(linux, /^ *depends_on formula: "dpkg" unless File\.executable\?\("\/usr\/bin\/dpkg-deb"\)$/m);
});

test("installs the Linux menu entry for the user and points it at absolute paths", () => {
  const linux = block("on_linux");
  assert.deepEqual(
    matches(linux, /^ *artifact "usr\/share\/applications\/Stay Awake\.desktop",\n *target: "(.*)"$/gm),
    ["~/.local/share/applications/Stay Awake.desktop"],
  );
  assert.match(linux, /"Exec=stay-awake",\n *"Exec=\{\{HOMEBREW_PREFIX\}\}\/bin\/stay-awake"$/m);
  assert.match(linux, /"Icon=stay-awake",\n *"Icon=\{\{staged_path\}\}\/usr\/share\/icons\/[^"]*\/stay-awake\.png"$/m);
});

test("zaps the settings and app data on each platform, and the login entry on Linux", () => {
  const zapped = (name) => matches(block(name).match(/zap trash: \[([^]*?)\]/)[1], /"([^"]*)"/g);
  assert.deepEqual(zapped("on_macos"), [
    "~/Library/Application Support/com.shoootyou.stay-awake",
    "~/Library/Application Support/stay-awake",
    "~/Library/Preferences/com.shoootyou.stay-awake.plist",
  ]);
  assert.deepEqual(zapped("on_linux"), [
    "~/.config/autostart/Stay Awake.desktop",
    "~/.config/stay-awake",
    "~/.local/share/com.shoootyou.stay-awake",
  ]);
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
