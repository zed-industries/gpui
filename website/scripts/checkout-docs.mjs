import { execFileSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import { join, relative, sep } from "node:path";
import {
  resolveExamplePath,
  rustIncludePattern,
} from "../src/lib/gpui-docs.mjs";

export async function checkoutDocs({ directory, remote, commit }) {
  const git = (args, input) =>
    execFileSync("git", args, {
      cwd: directory,
      encoding: "utf8",
      env: { ...process.env, GIT_TERMINAL_PROMPT: "0" },
      input,
      timeout: 60_000,
    });

  git(["init", "--quiet"]);
  git(["remote", "add", "origin", remote]);
  git(["config", "remote.origin.promisor", "true"]);
  git(["config", "remote.origin.partialclonefilter", "blob:none"]);
  git([
    "fetch",
    "--quiet",
    "--no-tags",
    "--depth=1",
    "--filter=blob:none",
    "origin",
    commit,
  ]);
  git(["sparse-checkout", "set", "--no-cone", "/docs/src/"]);
  git(["checkout", "--quiet", "--detach", "FETCH_HEAD"]);

  // Git fetches blob contents lazily: first the book, then the specific example files it names.
  const chapters = git(["ls-files", "-z", "--", "docs/src"])
    .split("\0")
    .filter((path) => path.endsWith(".md"));
  const examples = new Set();
  for (const chapter of chapters) {
    const path = join(directory, chapter);
    const markdown = await readFile(path, "utf8");
    for (const [, , include] of markdown.matchAll(rustIncludePattern)) {
      const target = resolveExamplePath(directory, path, include);
      examples.add(relative(directory, target).split(sep).join("/"));
    }
  }
  if (examples.size > 0) {
    const patterns = [...examples].map(
      (path) => `/${path.replace(/[\\*?[\]]/g, "\\$&")}\n`,
    );
    git(["sparse-checkout", "add", "--stdin"], patterns.join(""));
    for (const path of examples) await readFile(join(directory, path));
  }
}
