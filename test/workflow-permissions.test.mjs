/**
 * @spec-handoff
 * @interface assertWorkflowPermissions(workflows: Map<string, object>): void
 * @behavior
 *   - Pins the effective permission map and declaration mode for every workflow job.
 *   - Requires CI and distribution jobs to inherit only their documented top-level grant.
 *   - Rejects unknown workflows and jobs, including jobs with extra read scopes.
 *   - Allows only Release Please to call the release workflow and release only by workflow_call.
 *   - Confines signing secrets to release and gives each job only its documented environment.
 *   - Passes every secret from Release Please to the two workflows it calls, and from no other job.
 *   - Confines the GitHub App variable (client id) and secret (key) to one token step in each of
 *     the two jobs that write to a repository, scoped to one repository and the permissions the
 *     job needs, and rejects a client id read from a secret.
 *   - Requires the cask to be written through the contents API with the tap token, without a
 *     checkout of the tap, and with no git credential or git commit commands in that job.
 *   - Rejects any workflow that names the retired tap token.
 *   - Runs Release Please only for pushes to main and forwards its release tag to callers.
 * @edge-cases
 *   - Rejects read-all and write-all permission shorthands.
 *   - Reports the workflow path and job for every missing table entry.
 * @see ../.github/workflows/release-please.yml
 */

import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { parseDocument } from "yaml";

const root = fileURLToPath(new URL("..", import.meta.url));
const workflowsDirectory = join(root, ".github/workflows");
const expectedTopLevelPermissions = new Map([
  ["ci.yml", { contents: "read" }],
  ["distribute.yml", { contents: "read" }],
  ["release-please.yml", {}],
  ["release.yml", { contents: "read" }],
]);
const expectedJobPermissions = new Map([
  ["ci.yml:commitlint", { declaration: "inherit", permissions: { contents: "read" } }],
  ["ci.yml:contract-tests", { declaration: "inherit", permissions: { contents: "read" } }],
  ["ci.yml:lint-and-check", { declaration: "inherit", permissions: { contents: "read" } }],
  ["ci.yml:cargo-audit", { declaration: "inherit", permissions: { contents: "read" } }],
  ["ci.yml:build", { declaration: "inherit", permissions: { contents: "read" } }],
  ["ci.yml:bundle", { declaration: "inherit", permissions: { contents: "read" } }],
  ["distribute.yml:update-homebrew", { declaration: "inherit", permissions: { contents: "read" } }],
  ["release-please.yml:release-please", { declaration: "explicit", permissions: {} }],
  ["release-please.yml:build", { declaration: "explicit", permissions: { contents: "write" } }],
  ["release-please.yml:distribute", { declaration: "explicit", permissions: { contents: "read" } }],
  ["release.yml:build-macos", { declaration: "explicit", permissions: { contents: "read" } }],
  ["release.yml:build-linux", { declaration: "explicit", permissions: { contents: "read" } }],
  ["release.yml:upload", { declaration: "explicit", permissions: { contents: "write" } }],
]);

const readWorkflows = () => new Map(readdirSync(workflowsDirectory)
  .filter((name) => name.endsWith(".yml") || name.endsWith(".yaml"))
  .sort()
  .map((name) => {
    const path = join(workflowsDirectory, name);
    const document = parseDocument(readFileSync(path, "utf8"));
    assert.deepEqual(document.errors, [], `.github/workflows/${name} must parse without errors`);
    return [name, document.toJS()];
  }));

const label = (workflow, job) => `.github/workflows/${workflow} job ${job}`;
const triggerNames = (workflow) => {
  const triggers = Object.hasOwn(workflow, "on") ? workflow.on : workflow.true;
  if (typeof triggers === "string") return [triggers];
  if (Array.isArray(triggers)) return triggers;
  return triggers && typeof triggers === "object" ? Object.keys(triggers) : [];
};
const environmentName = (job) => job.environment?.name ?? job.environment;
const expectedEnvironments = new Map([
  ["release.yml:build-macos", "public"],
  ["release-please.yml:release-please", "release"],
  ["distribute.yml:update-homebrew", "release"],
]);
const tokenAction = /^actions\/create-github-app-token@[0-9a-f]{40}$/;
const expectedTokenSteps = new Map([
  ["release-please.yml:release-please", {
    repositories: "stay-awake",
    permissions: { contents: "write", "pull-requests": "write" },
  }],
  ["distribute.yml:update-homebrew", {
    repositories: "homebrew-tap",
    permissions: { contents: "write" },
  }],
]);
const allowedTapReferences = new Set([
  "github.token",
  "vars.RELEASER_GITHUB_CLIENT_ID",
  "secrets.RELEASER_GITHUB_PRIVATE_KEY",
]);
const appClientId = "${{ vars.RELEASER_GITHUB_CLIENT_ID }}";
const appPrivateKey = "${{ secrets.RELEASER_GITHUB_PRIVATE_KEY }}";
const readWorkflowSources = () => readdirSync(workflowsDirectory)
  .filter((name) => name.endsWith(".yml") || name.endsWith(".yaml"))
  .map((name) => [name, readFileSync(join(workflowsDirectory, name), "utf8")]);
const assertWorkflowPermissions = (workflows) => {
  assert.deepEqual(
    [...workflows.keys()],
    [...expectedTopLevelPermissions.keys()],
    "workflow file set",
  );
  for (const expectedJob of expectedJobPermissions.keys()) {
    const [workflowName, jobName] = expectedJob.split(":");
    assert.ok(
      Object.hasOwn(workflows.get(workflowName)?.jobs ?? {}, jobName),
      `.github/workflows/${workflowName} has stale permission-table job ${jobName}`,
    );
  }

  for (const [name, workflow] of workflows) {
    const workflowPath = `.github/workflows/${name}`;
    assert.ok(
      Object.hasOwn(workflow, "permissions"),
      `${workflowPath} must declare top-level permissions`,
    );
    assert.deepEqual(
      workflow.permissions,
      expectedTopLevelPermissions.get(name),
      `${workflowPath} top-level permissions`,
    );
    assert.ok(
      workflow.jobs && typeof workflow.jobs === "object",
      `${workflowPath} must declare jobs`,
    );

    for (const [jobName, job] of Object.entries(workflow.jobs)) {
      const jobLabel = label(name, jobName);
      const hasOwnPermissions = Object.hasOwn(job, "permissions");
      const expected = expectedJobPermissions.get(`${name}:${jobName}`);
      assert.ok(
        expected,
        `${jobLabel} is not in the exact permission table`,
      );
      if (expected.declaration === "inherit") {
        assert.equal(hasOwnPermissions, false, `${jobLabel} must inherit top-level permissions`);
        assert.deepEqual(
          workflow.permissions,
          expected.permissions,
          `${jobLabel} inherited permissions`,
        );
        continue;
      }
      assert.equal(hasOwnPermissions, true, `${jobLabel} must declare permissions`);
      assert.notEqual(job.permissions, "read-all", `${jobLabel} must not use read-all`);
      assert.notEqual(job.permissions, "write-all", `${jobLabel} must not use write-all`);
      assert.deepEqual(job.permissions, expected.permissions, `${jobLabel} permissions`);
    }
  }
};

test("requires least-privilege permissions for every workflow and job", () => {
  assertWorkflowPermissions(readWorkflows());
});

test("allows release builds only from the release-please reusable-workflow caller", () => {
  const workflows = readWorkflows();
  const release = workflows.get("release.yml");

  assert.deepEqual(
    triggerNames(release).sort(),
    ["workflow_call"],
    ".github/workflows/release.yml triggers",
  );

  const callers = [...workflows].flatMap(([workflowName, workflow]) => Object.entries(workflow.jobs)
    .filter(([, job]) => job.uses === "./.github/workflows/release.yml")
    .map(([jobName]) => `${workflowName}:${jobName}`));
  assert.deepEqual(callers, ["release-please.yml:build"], "release workflow callers");
});

test("confines signing secrets and the environments to the jobs that need them", () => {
  const workflows = readWorkflows();
  const release = workflows.get("release.yml");
  const signingNames = [...new Set(
    JSON.stringify(release).match(/APPLE_[A-Z_]+/g) ?? [],
  )];
  assert.ok(signingNames.length > 0, "release workflow must name its signing secrets");

  for (const [workflowName, workflow] of workflows) {
    for (const [jobName, job] of Object.entries(workflow.jobs)) {
      const jobLabel = label(workflowName, jobName);
      assert.equal(
        environmentName(job),
        expectedEnvironments.get(`${workflowName}:${jobName}`),
        `${jobLabel} environment`,
      );
      if (workflowName !== "release.yml") {
        for (const signingName of signingNames) {
          assert.equal(
            JSON.stringify(job).includes(signingName),
            false,
            `${jobLabel} must not reference ${signingName}`,
          );
        }
      }
      if (workflowName === "distribute.yml" && jobName === "update-homebrew") {
        const references = JSON.stringify(job).match(/(?:(?:secrets|vars)\.[A-Z0-9_]+|github\.token)/g) ?? [];
        assert.ok(
          references.every((reference) => allowedTapReferences.has(reference)),
          `${jobLabel} may use only the App variable and key and github.token`,
        );
      }
    }
  }
});

test("names the Apple signing secrets only in the steps of the macOS build job", () => {
  const jobs = readWorkflows().get("release.yml").jobs;

  for (const [jobName, job] of Object.entries(jobs)) {
    const outsideSteps = JSON.stringify({ ...job, steps: undefined });
    assert.doesNotMatch(outsideSteps, /APPLE_/, `release.yml job ${jobName} names a signing secret outside its steps`);
    const naming = job.steps.filter((step) => /APPLE_/.test(JSON.stringify(step)));
    if (jobName !== "build-macos") assert.deepEqual(naming, [], `release.yml job ${jobName} names a signing secret`);
  }
  assert.ok(jobs["build-macos"].steps.some((step) => /APPLE_/.test(JSON.stringify(step))));
});

test("runs release please only for main pushes and forwards its created release tag", () => {
  const releasePlease = readWorkflows().get("release-please.yml");
  const tagName = "${{ needs.release-please.outputs.tag_name }}";
  const releaseCreated = "needs.release-please.outputs.release_created == 'true'";

  assert.deepEqual(triggerNames(releasePlease), ["push"], "release-please.yml triggers");
  assert.deepEqual(releasePlease.on.push, { branches: ["main"] }, "release-please.yml push trigger");
  assert.equal(releasePlease.jobs.build.if, releaseCreated, "release build release-created guard");
  assert.equal(releasePlease.jobs.build.with.tag_name, tagName, "release build tag source");
  assert.deepEqual(
    releasePlease.jobs.distribute.needs,
    ["release-please", "build"],
    "distribution dependencies",
  );
  assert.equal(releasePlease.jobs.distribute.if, releaseCreated, "distribution release-created guard");
  assert.equal(releasePlease.jobs.distribute.with.tag_name, tagName, "distribution tag source");
});

test("passes the secrets to the two called workflows by inheritance and nowhere else", () => {
  const workflows = readWorkflows();
  const passing = [...workflows].flatMap(([name, workflow]) => Object.entries(workflow.jobs)
    .filter(([, job]) => Object.hasOwn(job, "secrets"))
    .map(([jobName, job]) => [`${name}:${jobName}`, job.secrets]));

  assert.deepEqual(passing, [
    ["release-please.yml:build", "inherit"],
    ["release-please.yml:distribute", "inherit"],
  ], "only the two calls pass secrets, and they pass them all");
  for (const [name, workflow] of workflows) {
    const triggers = Object.hasOwn(workflow, "on") ? workflow.on : workflow.true;
    assert.equal(triggers?.workflow_call?.secrets, undefined, `${name} declares no secret map`);
  }
  const jobs = workflows.get("release-please.yml").jobs;
  assert.deepEqual(Object.keys(jobs).filter((name) => jobs[name].uses), ["build", "distribute"]);
});

test("keeps the GitHub App variable and key in one scoped token step per writing job", () => {
  const workflows = readWorkflows();
  const stepsWithAppSecrets = [];

  for (const [workflowName, workflow] of workflows) {
    for (const [jobName, job] of Object.entries(workflow.jobs)) {
      const key = `${workflowName}:${jobName}`;
      const jobLabel = label(workflowName, jobName);
      const naming = (job.steps ?? []).filter((step) => JSON.stringify(step).includes("RELEASER_"));
      assert.equal(
        JSON.stringify({ ...job, steps: undefined }).includes("RELEASER_"),
        false,
        `${jobLabel} must name the App variable and key only inside steps`,
      );
      const expected = expectedTokenSteps.get(key);
      if (!expected) {
        assert.deepEqual(naming, [], `${jobLabel} must not name the App variable or key`);
        continue;
      }

      assert.equal(naming.length, 1, `${jobLabel} must name the App variable and key in one step`);
      const [step] = naming;
      stepsWithAppSecrets.push(key);
      assert.match(step.uses, tokenAction, `${jobLabel} token step must be a pinned token action`);
      const permissionInputs = Object.fromEntries(Object.entries(step.with)
        .filter(([input]) => input.startsWith("permission-"))
        .map(([input, value]) => [input.slice("permission-".length), value]));
      assert.deepEqual(permissionInputs, expected.permissions, `${jobLabel} token permissions`);
      assert.equal(step.with.owner, "shoootyou", `${jobLabel} token owner`);
      assert.equal(step.with.repositories, expected.repositories, `${jobLabel} token repository`);
      assert.equal(step.with["client-id"], appClientId, `${jobLabel} token client id`);
      assert.equal(step.with["private-key"], appPrivateKey, `${jobLabel} token private key`);
      assert.deepEqual(
        Object.keys(step.with).filter((input) => !input.startsWith("permission-")).sort(),
        ["client-id", "owner", "private-key", "repositories"],
        `${jobLabel} token inputs`,
      );
    }
  }

  assert.deepEqual(stepsWithAppSecrets.sort(), [...expectedTokenSteps.keys()].sort());
});

test("reads the App client id from a variable and names the App's variable and key nowhere else", () => {
  const names = readWorkflowSources().flatMap(([name, source]) => {
    assert.doesNotMatch(source, /secrets\.RELEASER_GITHUB_CLIENT_ID/, `${name} reads the client id from a secret`);
    return (source.match(/RELEASER_\w+/g) ?? []).map((match) => `${name}:${match}`);
  });

  assert.deepEqual(names.sort(), [
    "distribute.yml:RELEASER_GITHUB_CLIENT_ID",
    "distribute.yml:RELEASER_GITHUB_PRIVATE_KEY",
    "release-please.yml:RELEASER_GITHUB_CLIENT_ID",
    "release-please.yml:RELEASER_GITHUB_PRIVATE_KEY",
  ]);
});

test("hands the release-please App token to release-please", () => {
  const steps = readWorkflows().get("release-please.yml").jobs["release-please"].steps;
  const tokenStep = steps.find((step) => step.uses?.startsWith("actions/create-github-app-token@"));
  const releaseStep = steps.find((step) => step.uses?.startsWith("googleapis/release-please-action@"));

  assert.equal(
    releaseStep.with.token,
    `\${{ steps.${tokenStep.id}.outputs.token }}`,
    "release-please token",
  );
});

test("writes the cask through the contents API with the tap token and no checkout", () => {
  const job = readWorkflows().get("distribute.yml").jobs["update-homebrew"];
  const tokenStep = job.steps.find((step) => step.uses?.startsWith("actions/create-github-app-token@"));
  const tokenOutput = `\${{ steps.${tokenStep.id}.outputs.token }}`;
  const writes = job.steps.filter((step) => /gh api\b[^]*--method PUT/.test(step.run ?? ""));

  assert.deepEqual(
    job.steps.filter((step) => step.uses?.startsWith("actions/checkout@")),
    [],
    "the tap must not be checked out",
  );
  assert.equal(writes.length, 1, "one step writes the cask");
  const [write] = writes;
  assert.equal(write.env.GH_TOKEN, tokenOutput, "the write step uses the tap token");
  assert.match(write.run, /repos\/shoootyou\/homebrew-tap\/contents\/Casks\/stay-awake\.rb/);
  assert.match(write.run, /-f branch=main/);
  assert.match(write.run, /\$\{sha:\+-f sha="\$sha"\}/, "an update sends the sha it replaces");
  assert.match(write.run, /^ *set -euo pipefail$/m, "a failed lookup stops the job");
  assert.match(
    write.run,
    /sha=\$\(gh api "repos\/shoootyou\/homebrew-tap\/contents\/Casks\?ref=main" \\\n\s+--jq '\.\[\] \| select\(\.name == "stay-awake\.rb"\) \| \.sha'\)/,
    "the sha comes from the directory listing, so only a missing file gives an empty answer",
  );
  assert.doesNotMatch(write.run, /2>\s*\/dev\/null|\|\|\s*sha=|--jq \.sha/, "the lookup hides no error");
  assert.match(write.run, /git hash-object/, "an unchanged cask skips the write");
  for (const step of job.steps) {
    const source = JSON.stringify(step);
    assert.doesNotMatch(source, /persist-credentials|git (?:push|config|commit|add)\b/);
    if (step !== write) {
      assert.equal(source.includes(tokenOutput), false, `step ${step.name} must not use the tap token`);
    }
  }
});

test("names no personal access token in any workflow", () => {
  for (const [name, source] of readWorkflowSources()) {
    assert.doesNotMatch(source, /TAP_GITHUB_TOKEN/, `.github/workflows/${name} names the tap token`);
  }
});
