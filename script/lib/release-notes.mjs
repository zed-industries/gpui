import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";

export const notesPath = "RELEASE_NOTES.md";
export const guidePath = "docs/src/reference/migrations.md";
const categories = new Map([
  ["breaking", "Breaking changes"],
  ["added", "Added"],
  ["changed", "Changed"],
  ["fixed", "Fixed"],
]);
const migrationUrl = "https://gpui.rs/docs/reference/migrations/#";
// Migrated entries retain their original attribution, not the conversion PR.
const attribution =
  / \(\[#(\d+)\]\(https:\/\/github\.com\/zed-industries\/gpui\/pull\/\1\)\)$/;

function parseFragment(path, slug, source) {
  const [paragraph, ...rest] = source.trim().split(/\n[ \t]*\n/);
  const summary = paragraph.replace(/\s*\n\s*/g, " ");
  const crate = /^([a-z][a-z0-9_-]*(?:, [a-z][a-z0-9_-]*)*): \S/.exec(
    summary,
  )?.[1];
  if (!crate || /^ {0,3}(?:[-+*]|#{1,6})\s/m.test(paragraph))
    throw new Error(
      `${path}: expected one paragraph starting with "crate_name: Summary"`,
    );
  if (
    summary
      .replace(attribution, "")
      .includes("github.com/zed-industries/gpui/pull/")
  )
    throw new Error(
      `${path}: invalid PR attribution; omit the PR link for new entries`,
    );
  const linked = /\[[^\]]+\]\(#migration\)/.test(summary);
  const hasSection = rest.length > 0;
  if (linked !== hasSection || summary.includes(migrationUrl))
    throw new Error(
      `${path}: pair a [link](#migration) with a migration section`,
    );

  let migration;
  if (linked) {
    const heading = rest.shift();
    const body = rest.join("\n\n").trim();
    if (!/^## \S[^\n]*$/.test(heading) || heading.includes("{#") || !body)
      throw new Error(
        `${path}: expected ## Title, a blank line and migration steps`,
      );
    // Code examples can contain comments that look like Markdown headings.
    let fence;
    for (const line of body.split("\n")) {
      const marker = /^ {0,3}(`{3,}|~{3,})/.exec(line)?.[1];
      if (fence) {
        if (marker?.startsWith(fence)) fence = undefined;
      } else if (marker) fence = marker;
      else if (/^ {0,3}#{1,3}(\s|$)/.test(line))
        throw new Error(`${path}: only one migration section is allowed`);
    }
    if (fence) throw new Error(`${path}: unclosed code fence`);
    migration = `#${heading} {#${slug}}\n\n${body}`;
  }
  return {
    path,
    crate,
    slug,
    migration,
    summary: summary.replaceAll("](#migration)", `](${migrationUrl}${slug})`),
  };
}

export function readRelease(root) {
  const read = (path) =>
    readFileSync(join(root, path), "utf8").replaceAll("\r\n", "\n");
  const notes = read(notesPath);
  const guide = read(guidePath);
  const ids = new Set();
  for (const [, id] of guide.matchAll(/^#+ .* \{#([\w-]+)\}$/gm)) {
    if (ids.has(id)) throw new Error(`${guidePath}: duplicate ID ${id}`);
    ids.add(id);
  }
  const summaries = new Set();
  const fragments = [];
  const list = (path) => readdirSync(join(root, path), { withFileTypes: true });
  for (const dir of list("release_notes")) {
    if (dir.name === "README.md" && dir.isFile()) continue;
    const folder = `release_notes/${dir.name}`;
    if (!dir.isDirectory() || !categories.has(dir.name))
      throw new Error(`${folder}: unexpected release note category`);
    for (const file of list(folder)) {
      const path = `${folder}/${file.name}`;
      const slug = /^([a-z0-9]+(?:-[a-z0-9]+)*)\.md$/.exec(file.name)?.[1];
      if (!file.isFile() || !slug)
        throw new Error(`${path}: expected kebab-case.md`);
      const fragment = parseFragment(path, slug, read(path));
      const summary = fragment.summary.replace(attribution, "");
      if (summaries.has(summary)) throw new Error(`${path}: duplicate summary`);
      summaries.add(summary);
      if (fragment.migration) {
        if (ids.has(slug) || /^v\d+-\d+-\d+$/.test(slug))
          throw new Error(
            `${path}: duplicate or reserved migration ID ${slug}`,
          );
        ids.add(slug);
      }
      fragments.push({ ...fragment, category: dir.name });
    }
  }
  fragments.sort(
    (a, b) =>
      a.crate.localeCompare(b.crate, "en") ||
      a.slug.localeCompare(b.slug, "en"),
  );
  return { notes, guide, fragments };
}

// Both preview and release insert the same Markdown at the same boundaries.
// The committed Unreleased sections must stay empty, even after a release.
function insert(source, heading, content) {
  const lines = source.split("\n");
  const start = lines.indexOf(heading);
  if (start < 0) throw new Error(`Missing ${heading}`);
  const history = lines
    .slice(start + 1)
    .join("\n")
    .trimStart();
  if (history && !history.startsWith("## "))
    throw new Error(
      `Put pending entries in release_notes/, not under ${heading}`,
    );
  if (!content) return source;
  return (
    [lines.slice(0, start + 1).join("\n"), content, history.trimEnd()]
      .filter(Boolean)
      .join("\n\n") + "\n"
  );
}

export function renderRelease({ notes, guide, fragments }, release) {
  const sections = [];
  const migrations = [];
  for (const [category, title] of categories) {
    const bullets = [];
    for (const fragment of fragments.filter((f) => f.category === category)) {
      let summary = fragment.summary;
      if (release && !attribution.test(summary)) {
        const pr = release.pullRequest(fragment.path);
        summary += ` ([#${pr}](https://github.com/zed-industries/gpui/pull/${pr}))`;
      }
      bullets.push(`- ${summary}`);
      if (fragment.migration) migrations.push(fragment.migration);
    }
    if (bullets.length) sections.push(`### ${title}\n\n${bullets.join("\n")}`);
  }
  if (release) {
    const title = `## ${release.version} — ${release.date}`;
    sections.unshift(title);
    if (migrations.length)
      migrations.unshift(
        `${title} {#v${release.version.replaceAll(".", "-")}}`,
      );
  }
  return {
    notes: insert(notes, "## Unreleased", sections.join("\n\n")),
    guide: insert(
      guide,
      "## Unreleased {#unreleased}",
      migrations.join("\n\n"),
    ),
  };
}
