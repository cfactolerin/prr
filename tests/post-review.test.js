import assert from "node:assert/strict"
import { spawnSync } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { test } from "node:test"
import { fileURLToPath } from "node:url"

const binary = fileURLToPath(new URL("../bin/prr-darwin-universal", import.meta.url))
const head = "0123456789abcdef0123456789abcdef01234567"

function fixture(t, liveMetadata) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "prr-post-review-")))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const pr = join(root, ".prr/workspace/acme-widgets-pr-7")
  const results = join(pr, "r1/results")
  const bin = join(root, "bin")
  mkdirSync(results, { recursive: true })
  mkdirSync(join(pr, "r1/repo"))
  mkdirSync(bin)
  writeFileSync(join(pr, "pr-info.json"), JSON.stringify({ owner: "acme", repo: "widgets", number: 7 }))
  writeFileSync(join(results, "pr-metadata.json"), JSON.stringify({ baseRefName: "main" }))
  const payload = { commit_id: head, event: "COMMENT", body: "Keep the exact body.\nSecond line." }
  const payloadPath = join(results, "payload.json")
  writeFileSync(payloadPath, JSON.stringify(payload))
  const posted = join(root, "posted.json")
  writeFileSync(join(bin, "git"), `#!${process.execPath}
console.log(${JSON.stringify(head)})
`, { mode: 0o755 })
  writeFileSync(join(bin, "gh"), `#!${process.execPath}
const { readFileSync, writeFileSync } = require("node:fs")
const args = process.argv.slice(2)
if (args[0] === "pr") {
  process.stdout.write("\\x1b[1;37m" + process.env.LIVE_METADATA + "\\x1b[m\\n")
} else if (args[0] === "api" && args.includes("POST")) {
  writeFileSync(process.env.POSTED, JSON.stringify({
    endpoint: args[1],
    payload: JSON.parse(readFileSync(args.at(-1), "utf8")),
    forceColor: process.env.CLICOLOR_FORCE,
  }), { flag: "wx" })
  console.log('{"state":"COMMENTED"}')
} else process.exit(3)
`, { mode: 0o755 })
  const env = { ...process.env, HOME: root, PATH: bin, CLICOLOR_FORCE: "1", POSTED: posted, LIVE_METADATA: liveMetadata }
  const run = () => spawnSync(binary, ["post-review", "acme/widgets#7", "--payload", payloadPath], { env, encoding: "utf8" })
  return { run, posted, payload }
}

function live(overrides = {}) {
  return JSON.stringify({ headRefOid: head, state: "OPEN", isDraft: false, baseRefName: "main", ...overrides })
}

test("post-review validates colored GitHub metadata and submits the confirmed payload once", (t) => {
  const { run, posted, payload } = fixture(t, live())
  const result = run()
  assert.equal(result.status, 0, result.stderr)
  assert.deepEqual(JSON.parse(readFileSync(posted, "utf8")), { endpoint: "repos/acme/widgets/pulls/7/reviews", payload, forceColor: "0" })
})

test("post-review never calls GitHub POST for stale, unready, or invalid colored metadata", (t) => {
  for (const [metadata, error] of [
    [live({ headRefOid: "a".repeat(40) }), /head changed/],
    [live({ baseRefName: "other" }), /base branch changed/],
    [live({ state: "CLOSED" }), /open and ready/],
    [live({ isDraft: true }), /open and ready/],
    ["not JSON", /gh pr view returned invalid JSON/],
  ]) {
    const { run, posted } = fixture(t, metadata)
    const result = run()
    assert.notEqual(result.status, 0)
    assert.match(result.stderr, error)
    assert.equal(existsSync(posted), false)
  }
})
