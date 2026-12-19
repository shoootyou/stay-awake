/**
 * @spec-handoff
 * @interface releaseWorkflowContracts(): void
 * @behavior
 *   - Keeps release metadata, release-please paths, and Linux packaging configuration aligned.
 *   - Requires the release workflow to build both platforms in parallel with no write token, hand
 *     their files on as artifacts and attach exactly two files to the release in one job.
 *   - Requires a failed build to fail the release: no job tolerates a failure or runs after one.
 *   - Keeps CI builds independent of commitlint and pins CI/release Linux runners to Ubuntu 24.04.
 *   - Requires uncommented, SHA-pinned checkout and setup-node steps in the contract-tests job.
 *   - Requires pull request CI to run Clippy on macOS and build unsigned bundles, and to have no Windows job.
 * @edge-cases
 *   - Release tags, names and paths flow through environment variables, not shell-expanded
 *     workflow expressions.
 *   - The upload job runs nothing the builds produced, downloads each file by the artifact id its own
 *     build job reported, and fails unless each directory holds exactly its expected file.
 *   - No job of the release workflows continues on error or runs when a job it needs failed.
 * @see ../.github/workflows/release.yml
 */

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { parseDocument } from "yaml";

const root = fileURLToPath(new URL("..", import.meta.url));
const read = (path) => readFileSync(join(root, path), "utf8");

const rawJobBlock = (workflow, name) => {
  const header = new RegExp(`^  ${name}:\\s*$`, "m");
  const match = header.exec(workflow);
  assert.notEqual(match, null, `missing ${name} job`);
  const start = match.index;
  const next = workflow.slice(start + match[0].length).search(/^  [\w-]+:/m);
  return workflow.slice(start, next === -1 ? undefined : start + match[0].length + next);
};

const jobBlock = (workflow, name) => withoutYamlComments(rawJobBlock(workflow, name));

const runBodies = (job) => [...job.matchAll(/^([ \t]*)(?:-\s+)?run:[ \t]*(.*)$/gm)].flatMap((match) => {
  const indentation = match[1].length;
  const value = match[2];
  if (!/^[>|][+-]?[ \t]*(?:#.*)?$/.test(value)) {
    if (value) return [value];
    const child = job.slice(match.index + match[0].length).match(/^([ \t]*)(\w[\w-]*):/m);
    if (child && child[1].length > indentation) return [];
    return [value];
  }

  const lines = job.slice(match.index + match[0].length).split(/(?<=\n)/);
  if (lines[0] === "\n") lines.shift();
  const body = [];
  for (const line of lines) {
    if (!/^[ \t]*\n$/.test(line) && !(line.match(/^ */)?.[0].length > indentation)) break;
    body.push(line);
  }
  return [body.join("")];
});

const needsJobs = (job) => {
  const match = /^ {4}needs:[ \t]*(.*)$/m.exec(job);
  if (!match) return [];
  if (match[1]) {
    return match[1].replace(/\s+#.*$/, "").trim().replace(/^\[|\]$/g, "")
      .split(",").map((name) => name.trim());
  }

  return job.slice(match.index + match[0].length)
    .match(/^ {6}- ([\w-]+)$/gm)?.map((line) => line.trim().slice(2)) ?? [];
};

const cargoPackageVersion = (cargo) => {
  const packageHeader = /^\[package\]\s*(#.*)?$/m.exec(cargo);
  if (!packageHeader) return undefined;
  const start = packageHeader.index;
  const end = cargo.indexOf("\n[", start + packageHeader[0].length);
  return /^version\s*=\s*"([^"]+)"/m.exec(cargo.slice(start, end === -1 ? undefined : end))?.[1];
};

const assertNodeTestCommandsAreOrdered = (runs) => {
  const installIndex = runs.indexOf("npm ci");
  const testIndex = runs.indexOf("npm test");
  assert.ok(installIndex >= 0, "npm ci must be present");
  assert.ok(testIndex >= 0, "npm test must be present");
  assert.equal(installIndex < testIndex, true, "npm ci must run before npm test");
};

const contractTestActionPin = (job, action) => {
  const match = new RegExp(
    `^\\s*(?:-\\s+)?uses:\\s*${action}@([0-9a-f]{40})\\s+#\\s+v[\\d.]+\\s*$`,
    "m",
  ).exec(job);
  assert.notEqual(match, null, `contract-tests must use uncommented ${action} pin`);
  return match[1];
};

const matrixOs = (job) => {
  const match = /^ {8}os:[ \t]*(.*)$/m.exec(job);
  if (!match) return [];
  if (match[1]) return match[1].replace(/^\[|\]$/g, "").split(",").map((label) => label.trim());

  return job.slice(match.index + match[0].length)
    .match(/^ {10}- ([\w.-]+)$/gm)?.map((line) => line.trim().slice(2)) ?? [];
};

// Every runner is a fixed image: Ubuntu 24.04, and macOS 26 on arm64 for the Apple silicon DMG.
const runnerLabels = (job) => {
  const match = /^ {4}runs-on:[ \t]*(.*)$/m.exec(job);
  assert.notEqual(match, null, "job must declare runs-on");
  const label = match[1].trim();
  return label === "${{ matrix.os }}" ? matrixOs(job) : [label];
};

// This small YAML scanner does not distinguish block scalar contents from YAML comments.
const withoutYamlComments = (yaml) => yaml.split("\n").map((line) => {
  if (/^\s*#/.test(line)) return "";
  let quote = "";
  for (let index = 0; index < line.length; index += 1) {
    const character = line[index];
    if (quote) {
      if (character === quote && (quote === "'" || line[index - 1] !== "\\")) quote = "";
    } else if (character === "'" || character === "\"") {
      quote = character;
    } else if (character === "#" && /\s/.test(line[index - 1] ?? "")) {
      return line.slice(0, index);
    }
  }
  return line;
}).join("\n");

test("keeps the frontend and Tauri release versions synchronized", () => {
  const packageVersion = JSON.parse(read("package.json")).version;
  const tauriVersion = JSON.parse(read("src-tauri/tauri.conf.json")).version;
  const cargoVersion = cargoPackageVersion(read("src-tauri/Cargo.toml"));

  assert.equal(packageVersion, tauriVersion);
  assert.equal(packageVersion, cargoVersion);
  assert.equal(JSON.parse(read(".release-please-manifest.json"))["src-tauri"], cargoVersion);
});

test("reads the Cargo version only from the package table", () => {
  assert.equal(cargoPackageVersion("[package]\nname = \"stay-awake\"\n[dependencies]\nexample = { version = \"9.9.9\" }\n"), undefined);
  assert.equal(cargoPackageVersion("[package] # package metadata\r\nversion = \"1.2.3\"\r\n"), "1.2.3");
});

test("keeps release-please extra files inside the package path and synchronized", () => {
  const extraFiles = JSON.parse(read("release-please-config.json")).packages["src-tauri"]["extra-files"];
  const packageFile = extraFiles.find((file) => file.path === "/package.json");
  const tauriFile = extraFiles.find((file) => file.path === "tauri.conf.json");

  assert.deepEqual(packageFile, { type: "json", path: "/package.json", jsonpath: "$.version" });
  assert.deepEqual(tauriFile, { type: "json", path: "tauri.conf.json", jsonpath: "$.version" });
  for (const file of extraFiles) assert.doesNotMatch(file.path, /\.\./, "release-please paths cannot escape src-tauri");
});

test("keeps Linux packaging limited to deb without updater artifacts", () => {
  const linux = JSON.parse(read("src-tauri/tauri.linux.conf.json"));

  assert.deepEqual(linux.bundle.targets, ["deb"]);
  assert.equal("createUpdaterArtifacts" in linux.bundle, false);
});

test("keeps the required Linux packages and executable installer in one repository-owned script", (t) => {
  const installer = read("scripts/install-linux-dependencies.sh");
  const installerPath = join(root, "scripts/install-linux-dependencies.sh");

  for (const packageName of [
    "build-essential",
    "libgtk-3-dev",
    "libwebkit2gtk-4.1-dev",
    "libayatana-appindicator3-dev",
    "librsvg2-dev",
    "patchelf",
  ]) {
    assert.match(installer, new RegExp(`\\b${packageName}\\b`));
  }
  // The development packages pull pkgconf; rustls does not require OpenSSL headers.
  assert.doesNotMatch(installer, /\b(?:pkg-config|libssl-dev)\b/);
  assert.doesNotMatch(installer, /--no-install-recommends/);
  assert.notEqual(statSync(installerPath).mode & 0o111, 0, "installer must be executable on disk");

  try {
    const entry = execFileSync("git", ["ls-files", "-s", "scripts/install-linux-dependencies.sh"], {
      cwd: root,
      encoding: "utf8",
    });
    assert.match(entry, /^100755\s/);
  } catch (error) {
    const details = `${error?.stderr ?? ""}${error?.message ?? ""}`;
    if (/pathspec .* did not match any files/.test(details)) throw error;
    t.skip("cannot inspect tracked executable mode");
  }
});

test("documents the same apt packages, in the same order, as the shared installer", () => {
  const installer = read("scripts/install-linux-dependencies.sh");
  const scriptPackages = /^packages=\(\n([^)]*)\)/m.exec(installer)?.[1].split("\n").map((line) => line.trim()).filter(Boolean);
  const command = /^sudo apt-get install -y (.+)$/m.exec(read("CONTRIBUTING.md"));

  assert.ok(scriptPackages?.length > 0, "installer lists its packages");
  assert.notEqual(command, null, "CONTRIBUTING.md shows the apt-get install command");
  assert.deepEqual(command[1].split(" "), scriptPackages);
});

test("uses sudo only when the Linux dependency installer is not root", () => {
  const installer = read("scripts/install-linux-dependencies.sh");
  const aptGetLines = installer.split("\n").filter((line) => /\bapt-get\b/.test(line) && !/^\s*#/.test(line));

  assert.match(installer, /SUDO=\(\)\s*\nif \[ "\$\(id -u\)" -ne 0 \]; then\s*\n  SUDO=\(sudo\)\s*\nfi/);
  assert.ok(aptGetLines.length >= 2, "installer must contain at least two apt-get commands");
  for (const line of aptGetLines) {
    assert.match(line, /^"\$\{SUDO\[@\]\}"\s+apt-get\b/);
  }
});

test("makes Linux CI and tagged releases invoke the shared prerequisite installer", () => {
  const ci = read(".github/workflows/ci.yml");
  const release = read(".github/workflows/release.yml");

  for (const workflow of [ci, release]) {
    assert.match(workflow, /scripts\/install-linux-dependencies\.sh/);
    assert.doesNotMatch(workflow, /apt-get install/);
  }
});

test("keeps CI builds independent from commitlint while retaining commitlint as a separate check", () => {
  const ci = read(".github/workflows/ci.yml");
  const build = jobBlock(ci, "build");

  jobBlock(ci, "commitlint");
  assert.deepEqual(needsJobs(jobBlock(ci, "lint-and-check")), []);
  assert.deepEqual(needsJobs(jobBlock(ci, "cargo-audit")), []);
  assert.deepEqual(needsJobs(build).sort(), ["cargo-audit", "lint-and-check"]);
  assert.deepEqual(needsJobs(jobBlock(ci, "contract-tests")), []);
});

test("runs Clippy on macOS and builds nothing for Windows", () => {
  const ci = read(".github/workflows/ci.yml");
  const build = jobBlock(ci, "build");

  assert.deepEqual(runnerLabels(build), ["macos-26", "ubuntu-24.04"]);
  assert.match(
    build,
    /if: runner\.os == 'macOS'\n {8}working-directory: src-tauri\n {8}run: cargo clippy --locked --all-targets -- -D warnings/,
  );
  assert.match(build, /^ {10}components: clippy$/m, "build job must install the clippy component");
  assert.doesNotMatch(ci, /windows/i, "CI has no Windows job");
});

test("builds the release bundles on pull requests without any secret", () => {
  const ci = read(".github/workflows/ci.yml");
  const bundle = jobBlock(ci, "bundle");
  const runs = runBodies(bundle);

  assert.deepEqual(runnerLabels(bundle), ["macos-26", "ubuntu-24.04"]);
  assert.deepEqual(needsJobs(bundle).sort(), ["cargo-audit", "lint-and-check"]);
  assert.ok(runs.includes("npx tauri build --ci --verbose"), "bundle job builds with the project's own config");
  assert.doesNotMatch(bundle, /--config|createUpdaterArtifacts/, "no updater setting is left to override");
  assert.doesNotMatch(bundle, /secrets\.|vars\.|environment:|APPLE_|TAURI_SIGNING_PRIVATE_KEY/);
  assert.match(bundle, /TAURI_LINUX_AYATANA_APPINDICATOR: true/);
  assert.match(bundle, /scripts\/install-linux-dependencies\.sh/);
});

test("runs Node contract tests independently in pull request CI", () => {
  const workflow = read(".github/workflows/ci.yml");
  const contractTests = jobBlock(workflow, "contract-tests");
  const rawContractTests = rawJobBlock(workflow, "contract-tests");
  const runs = runBodies(contractTests);

  assert.match(contractTests, /^ {4}runs-on: ubuntu-24\.04$/m);
  assert.equal(
    contractTestActionPin(rawContractTests, "actions/checkout"),
    contractTestActionPin(rawJobBlock(workflow, "build"), "actions/checkout"),
  );
  assert.equal(
    contractTestActionPin(rawContractTests, "actions/setup-node"),
    contractTestActionPin(rawJobBlock(workflow, "build"), "actions/setup-node"),
  );
  assert.match(contractTests, /node-version: 26/);
  assertNodeTestCommandsAreOrdered(runs);
});

test("rejects commented contract-test action pins and missing pin comments", () => {
  const checkout = "3d3c42e5aac5ba805825da76410c181273ba90b1";
  const setupNode = "949feb2413d6458794dcd2491c4babbbce0c15c1";
  const valid = `
      - uses: actions/checkout@${checkout} # v7.0.1
      - uses: actions/setup-node@${setupNode} # v7.1.0
`;
  const commentedCheckout = `
      # uses: actions/checkout@${checkout} # v7.0.1
      - uses: actions/cache@55cc8345863c7cc4c66a329aec7e433d2d1c52a9 # v6.1.0
      - uses: actions/setup-node@${setupNode} # v7.1.0
`;
  const checkoutWithoutVersionComment = `
      - uses: actions/checkout@${checkout}
      - uses: actions/setup-node@${setupNode} # v7.1.0
`;

  assert.doesNotThrow(() => {
    contractTestActionPin(valid, "actions/checkout");
    contractTestActionPin(valid, "actions/setup-node");
  });
  assert.throws(
    () => contractTestActionPin(commentedCheckout, "actions/checkout"),
    /contract-tests must use uncommented actions\/checkout pin/,
  );
  assert.throws(
    () => contractTestActionPin(checkoutWithoutVersionComment, "actions/checkout"),
    /contract-tests must use uncommented actions\/checkout pin/,
  );
});

test("parses list and indented run bodies", () => {
  assert.deepEqual(runBodies("        - run: npm ci\n          run: npm test\n"), ["npm ci", "npm test"]);
  assert.deepEqual(runBodies("        - run: |\n            npm ci\n            npm test\n"), ["            npm ci\n            npm test\n"]);
  assert.deepEqual(runBodies("          run: >\n            npm test\n"), ["            npm test\n"]);
  assert.deepEqual(runBodies("\n\n        - run: |\n            npm ci\n"), ["            npm ci\n"]);
  assert.deepEqual(runBodies("    defaults:\n      run:\n        working-directory: src\n"), []);
  assert.deepEqual(runBodies("        - run: npm ci\n"), ["npm ci"]);
});

test("rejects a contract-test command list without npm ci", () => {
  assert.throws(() => assertNodeTestCommandsAreOrdered(["npm test"]), /npm ci must be present/);
});

test("parses flow-style needs with trailing whitespace and comments", () => {
  assert.deepEqual(
    needsJobs("  build:\n    needs: [lint-and-check, cargo-audit]  # direct prerequisites\n"),
    ["lint-and-check", "cargo-audit"],
  );
});

test("resolves the expected number of runner labels in CI and release workflows", () => {
  for (const [path, expectedCount] of [
    [".github/workflows/ci.yml", 8],
    [".github/workflows/release.yml", 3],
  ]) {
    const workflow = read(path);
    const jobs = [...workflow.slice(workflow.indexOf("\njobs:\n")).matchAll(/^ {2}([\w-]+):\s*$/gm)]
      .map((match) => match[1]);
    const labels = jobs.flatMap((name) => runnerLabels(jobBlock(workflow, name)));

    assert.equal(labels.length, expectedCount, `${path} resolved runner-label count`);
  }
});

test("pins every Linux CI and release runner, including matrix Linux, to ubuntu-24.04", () => {
  for (const path of [".github/workflows/ci.yml", ".github/workflows/release.yml"]) {
    const workflow = read(path);
    const jobs = [...workflow.slice(workflow.indexOf("\njobs:\n")).matchAll(/^ {2}([\w-]+):\s*$/gm)]
      .map((match) => match[1]);
    for (const name of jobs) {
      for (const label of runnerLabels(jobBlock(workflow, name))) {
        if (label.startsWith("ubuntu-")) assert.equal(label, "ubuntu-24.04", `${path} ${name}`);
        if (label.startsWith("macos-")) assert.equal(label, "macos-26", `${path} ${name}`);
        assert.doesNotMatch(label, /^windows-/, `${path} ${name} runs on Windows`);
      }
    }
  }
});

test("uses no floating runner label in any workflow", () => {
  for (const name of readdirSync(join(root, ".github/workflows"))) {
    const workflow = read(`.github/workflows/${name}`);
    assert.doesNotMatch(workflow, /\b(?:macos|ubuntu|windows)-latest\b/, `${name} uses a floating runner label`);
    for (const [, label] of workflow.matchAll(/^ {4}runs-on:[ \t]*(\S+)/gm)) {
      assert.match(label, /^(?:ubuntu-24\.04|macos-26|\$\{\{)/, `${name} runner ${label}`);
    }
  }
});

test("pins every external workflow action to a SHA with a version comment", () => {
  for (const [path, expectedExternalActions] of [
    [".github/workflows/release.yml", 14],
    [".github/workflows/ci.yml", 16],
    [".github/workflows/distribute.yml", 1],
    [".github/workflows/release-please.yml", 2],
  ]) {
    const externalActions = read(path).split("\n")
      .map((line) => /^\s*(?:-\s+)?uses:\s*(.+)$/.exec(line)?.[1])
      .filter((action) => action && !action.startsWith("./.github/workflows/"));

    assert.equal(externalActions.length, expectedExternalActions, `${path} external action count`);
    for (const action of externalActions) {
      assert.match(action, /^[\w-]+\/[\w.-]+@[0-9a-f]{40} # (v[\d.]+|action-v[\d.]+)$/);
    }
  }
});

const releaseJobs = () => parseDocument(read(".github/workflows/release.yml")).toJS().jobs;
const tagPattern = "^v?[0-9]+\\.[0-9]+\\.[0-9]+([.-][0-9A-Za-z.-]+)?$";
const uploadArtifact = /^actions\/upload-artifact@[0-9a-f]{40}$/;
const downloadArtifact = /^actions\/download-artifact@[0-9a-f]{40}$/;

test("has no job that creates a release or parses an HTTP error", () => {
  const release = read(".github/workflows/release.yml");

  assert.deepEqual(Object.keys(releaseJobs()), ["build-macos", "build-linux", "upload"]);
  assert.doesNotMatch(release, /create-release|release-id|releases\/tags|gh api|HTTP 404|releases"/);
});

test("builds macOS and Linux in parallel, and uploads after both", () => {
  const release = read(".github/workflows/release.yml");

  for (const name of ["build-macos", "build-linux"]) {
    assert.deepEqual(needsJobs(jobBlock(release, name)), [], `${name} waits for nothing`);
  }
  assert.deepEqual(needsJobs(jobBlock(release, "upload")), ["build-macos", "build-linux"]);
  assert.doesNotMatch(jobBlock(release, "upload"), /^ {4}if:/m, "upload runs only when both builds succeeded");
});

test("builds with no write permission, no token and no release to write to", () => {
  const release = read(".github/workflows/release.yml");
  const jobs = releaseJobs();

  for (const name of ["build-macos", "build-linux"]) {
    const block = jobBlock(release, name);
    assert.deepEqual(jobs[name].permissions, { contents: "read" }, `${name} permissions`);
    assert.doesNotMatch(
      block,
      /releaseId|tagName|GITHUB_TOKEN|github\.token|RELEASER_|contents: write|gh release|gh api/,
      `${name} holds nothing that could write to the release`,
    );
    const checkout = jobs[name].steps.find((step) => step.uses?.startsWith("actions/checkout@"));
    assert.equal(checkout.with["persist-credentials"], false, `${name} leaves no token in .git`);
    const action = jobs[name].steps.filter((step) => step.uses?.startsWith("tauri-apps/tauri-action@"));
    assert.equal(action.length, 1, `${name} runs tauri-action once`);
    assert.deepEqual(Object.keys(action[0].with), ["args"], `${name} only builds`);
  }
});

test("stages each file under its release name and hands it on by exact artifact name", () => {
  const jobs = releaseJobs();

  for (const [name, artifact, file] of [
    ["build-macos", "release-macos", "Stay.Awake_${version}_aarch64.dmg"],
    ["build-linux", "release-linux", "Stay.Awake_${version}_amd64.deb"],
  ]) {
    const steps = jobs[name].steps;
    const stage = steps.find((step) => step.id === "stage");
    const handOver = steps.find((step) => uploadArtifact.test(step.uses ?? ""));

    assert.ok(stage.run.includes(`"$RUNNER_TEMP/stage/${file}"`), `${name} stages ${file}`);
    assert.ok(stage.run.includes(`echo "file=$RUNNER_TEMP/stage/${file}" >> "$GITHUB_OUTPUT"`), name);
    assert.ok(stage.run.includes(tagPattern), `${name} checks the tag pattern`);
    assert.deepEqual(stage.env, { TAG_NAME: "${{ inputs.tag_name }}" }, `${name} stage env`);
    assert.doesNotMatch(stage.run, /\$\{\{/, `${name} stage script takes nothing but env`);
    assert.ok(steps.indexOf(stage) < steps.indexOf(handOver), `${name} stages before it hands over`);
    assert.deepEqual(handOver.with, {
      name: artifact,
      path: "${{ steps.stage.outputs.file }}",
      "if-no-files-found": "error",
      "retention-days": 3,
      overwrite: true,
    }, `${name} artifact`);
  }
});

test("reports the id of each artifact as a job output of the build that made it", () => {
  const jobs = releaseJobs();

  for (const name of ["build-macos", "build-linux"]) {
    assert.deepEqual(
      jobs[name].outputs,
      { "artifact-id": "${{ steps.handover.outputs.artifact-id }}" },
      `${name} outputs`,
    );
    const handOver = jobs[name].steps.filter((step) => uploadArtifact.test(step.uses ?? ""));
    assert.equal(handOver.length, 1, `${name} hands over one artifact`);
    assert.equal(handOver[0].id, "handover", `${name} artifact step id`);
  }
});

test("downloads each artifact by the id its own build job reported, into its own directory", () => {
  const job = releaseJobs().upload;
  const downloads = job.steps.filter((step) => downloadArtifact.test(step.uses ?? ""));

  assert.deepEqual(downloads.map((step) => step.with), [
    {
      "artifact-ids": "${{ needs.build-macos.outputs.artifact-id }}",
      path: "${{ runner.temp }}/release-files/macos",
    },
    {
      "artifact-ids": "${{ needs.build-linux.outputs.artifact-id }}",
      path: "${{ runner.temp }}/release-files/linux",
    },
  ], "one download per id, with no name, pattern or merge");
  assert.deepEqual(job.steps[0].env, {
    TAG_NAME: "${{ inputs.tag_name }}",
    MACOS_ARTIFACT_ID: "${{ needs.build-macos.outputs.artifact-id }}",
    LINUX_ARTIFACT_ID: "${{ needs.build-linux.outputs.artifact-id }}",
  });
  assert.ok(job.steps[0].run.includes('[[ ! "$MACOS_ARTIFACT_ID" =~ ^[0-9]+$ || ! "$LINUX_ARTIFACT_ID" =~ ^[0-9]+$ ]]'));
  assert.ok(job.steps.indexOf(downloads[0]) > 0, "the ids are checked before anything is downloaded");
});

test("attaches exactly the two release files in a job with no checkout, environment or secret", () => {
  const release = read(".github/workflows/release.yml");
  const job = releaseJobs().upload;
  const block = jobBlock(release, "upload");
  const dmg = "Stay.Awake_${version}_aarch64.dmg";
  const deb = "Stay.Awake_${version}_amd64.deb";

  assert.deepEqual(job.permissions, { contents: "write" });
  assert.equal(job.environment, undefined, "upload names no environment");
  assert.doesNotMatch(block, /secrets\.|vars\.|APPLE_|RELEASER_|actions\/checkout|steps\./);
  assert.deepEqual(
    job.steps.filter((step) => step.uses).map((step) => step.uses.split("@")[0]),
    ["actions/download-artifact", "actions/download-artifact"],
    "upload uses two actions: the downloads",
  );

  const check = job.steps.find((step) => step.run?.includes("find "));
  assert.ok(check.run.includes(`find "$1" -mindepth 1 -printf '%P\\n' | sort`), "found set");
  assert.ok(check.run.includes('if [ "$found" != "$2" ]; then'), "any other set fails");
  const lines = check.run.split("\n").map((line) => line.trim());
  assert.ok(lines.includes(`check "$FILES_DIR/macos" "${dmg}"`), "the macOS directory holds the dmg alone");
  assert.ok(lines.includes(`check "$FILES_DIR/linux" "${deb}"`), "the Linux directory holds the deb alone");
  const attach = job.steps.find((step) => step.run?.includes("gh release upload"));
  assert.ok(attach.run.includes('gh release upload "$TAG_NAME" \\\n'), "attaches to the tag");
  assert.ok(attach.run.includes(`"$FILES_DIR/macos/${dmg}" \\\n`));
  assert.ok(attach.run.includes(`"$FILES_DIR/linux/${deb}" \\\n`));
  assert.ok(attach.run.includes('--clobber --repo "$GITHUB_REPOSITORY"'), "re-runs replace the files");
  assert.deepEqual(Object.keys(attach.env).sort(), ["FILES_DIR", "GH_TOKEN", "TAG_NAME"]);
  assert.equal(attach.env.GH_TOKEN, "${{ github.token }}");
  assert.ok(job.steps[0].run.includes(tagPattern), "the tag is checked first");
  for (const step of job.steps.filter((entry) => entry.run)) {
    assert.doesNotMatch(step.run, /\$\{\{/, "tags, names, ids and paths reach the shell through env only");
  }
});

test("keeps Apple signing exclusive to the public macOS build and publishes no updater file", () => {
  const release = read(".github/workflows/release.yml");
  const macos = jobBlock(release, "build-macos");
  const linux = jobBlock(release, "build-linux");

  assert.match(macos, /^ {4}environment: public$/m);
  assert.match(macos, /APPLE_/);
  assert.doesNotMatch(linux, /APPLE_/);
  for (const name of readdirSync(join(root, ".github/workflows"))) {
    assert.doesNotMatch(
      read(`.github/workflows/${name}`),
      /uploadUpdaterJson|TAURI_SIGNING|latest\.json|createUpdaterArtifacts/,
      `${name} still names the updater`,
    );
  }
});

test("fails the release when the Linux build fails", () => {
  const release = read(".github/workflows/release.yml");

  assert.doesNotMatch(release, /^ +report-linux:/m, "no job reports a tolerated Linux failure");
  assert.doesNotMatch(release, /linux-build-failed/, "no output carries a tolerated Linux failure");
  for (const name of readdirSync(join(root, ".github/workflows"))) {
    const workflow = withoutYamlComments(read(`.github/workflows/${name}`));
    assert.doesNotMatch(workflow, /continue-on-error/, `${name} tolerates a failed job or step`);
    assert.doesNotMatch(workflow, /^ {4}if:.*(?:always|failure|cancelled)\(\)/m, `${name} runs a job after a failure`);
  }
});

test("keeps the release build and distribution workflow chain intact", () => {
  const releasePlease = read(".github/workflows/release-please.yml");
  const build = jobBlock(releasePlease, "build");
  const distribute = jobBlock(releasePlease, "distribute");

  assert.match(build, /uses: \.\/\.github\/workflows\/release\.yml/);
  assert.match(distribute, /^ {4}needs: \[release-please, build\]$/m);
  assert.match(distribute, /uses: \.\/\.github\/workflows\/distribute\.yml/);
  assert.match(read(".github/workflows/distribute.yml"), /^jobs:/m);
});
