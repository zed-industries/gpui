import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";
import { test } from "node:test";
import { checkoutDocs } from "../scripts/checkout-docs.mjs";

test("fetches the pinned chapter and its examples without downloading unrelated framework blobs", async () => {
  const root = await mkdtemp(join(tmpdir(), "gpui-docs-test-"));
  try {
    const origin = join(root, "origin");
    const snapshot = join(root, "snapshot");
    const git = (cwd, ...args) =>
      execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
    await mkdir(origin);
    await mkdir(snapshot);
    git(origin, "init", "--quiet");
    git(origin, "config", "uploadpack.allowFilter", "true");
    git(origin, "config", "user.name", "GPUI docs test");
    git(origin, "config", "user.email", "gpui-docs-test@example.com");

    const chapter = [
      "## An example",
      "",
      "```rust",
      "{{#include ../../../crates/gpui/examples/counter.rs:1:1}}",
      "```",
    ].join("\n");
    const files = {
      "docs/src/SUMMARY.md":
        "# Summary\n\n- [Example](./concepts/example.md)\n",
      "docs/src/concepts/example.md": chapter,
      "crates/gpui/examples/counter.rs": "fn counter() {}\n",
      "crates/gpui/examples/unrelated.rs": "fn another_example() {}\n",
      "crates/gpui/src/lib.rs": "pub fn framework_code() {}\n",
    };
    for (const [path, content] of Object.entries(files)) {
      const target = join(origin, path);
      await mkdir(dirname(target), { recursive: true });
      await writeFile(target, content);
    }
    git(origin, "add", ".");
    git(origin, "commit", "--quiet", "-m", "Add docs and framework");
    const commit = git(origin, "rev-parse", "HEAD");
    await writeFile(
      join(origin, "docs/src/concepts/example.md"),
      "# New version",
    );
    git(origin, "commit", "--quiet", "-am", "Update the chapter");

    await checkoutDocs({
      directory: snapshot,
      remote: pathToFileURL(origin).href,
      commit,
    });
    assert.equal(
      await readFile(join(snapshot, "docs/src/concepts/example.md"), "utf8"),
      chapter,
    );
    assert.equal(
      await readFile(join(snapshot, "crates/gpui/examples/counter.rs"), "utf8"),
      files["crates/gpui/examples/counter.rs"],
    );
    assert.equal(git(snapshot, "rev-parse", "--is-shallow-repository"), "true");

    const missing = new Set(
      git(snapshot, "rev-list", "--objects", "--missing=print", "HEAD").split(
        "\n",
      ),
    );
    for (const path of [
      "crates/gpui/examples/unrelated.rs",
      "crates/gpui/src/lib.rs",
    ]) {
      assert.ok(
        !existsSync(join(snapshot, path)),
        `${path} was not checked out`,
      );
      assert.ok(
        missing.has(`?${git(origin, "rev-parse", `${commit}:${path}`)}`),
        `${path} was not downloaded`,
      );
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
