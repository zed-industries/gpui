import { mkdtemp, readFile, rename, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { checkoutDocs } from "./checkout-docs.mjs";

const root = new URL("../", import.meta.url);
const { repository, commit } = JSON.parse(
  await readFile(new URL("gpui-docs.json", root), "utf8"),
);
const source = JSON.stringify({ repository, commit, format: "sparse-v1" });
const snapshot = new URL(".gpui-docs/", root);
const stamp = new URL(".source.json", snapshot);

if ((await readFile(stamp, "utf8").catch(() => null)) !== source) {
  const temporary = await mkdtemp(fileURLToPath(new URL(".gpui-docs-", root)));
  try {
    await checkoutDocs({
      directory: temporary,
      remote: `https://github.com/${repository}.git`,
      commit,
    });
    await readFile(join(temporary, "docs/src/SUMMARY.md"), "utf8");
    await rm(join(temporary, ".git"), { recursive: true });
    await writeFile(join(temporary, ".source.json"), source);

    // Replace the cache only after the new snapshot has been downloaded and checked.
    await rm(snapshot, { recursive: true, force: true });
    await rename(temporary, snapshot);
    console.log(`Loaded GPUI docs from ${repository}@${commit}`);
  } finally {
    await rm(temporary, { recursive: true, force: true });
  }
}
