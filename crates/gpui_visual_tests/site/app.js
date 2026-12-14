// The GPUI visual test site. `.github/scripts/visual-site.sh` writes `data/index.json` and the
// images and reports it points to; everything here is drawn from those in the browser.

const main = document.getElementById("main");
const tooltip = document.getElementById("tooltip");
const SERIES = ["var(--series-1)", "var(--series-2)", "var(--series-3)"];
const SVG_NS = "http://www.w3.org/2000/svg";

let index = null;
const manifests = new Map();
const reports = new Map();

function h(tag, attributes = {}, ...children) {
  const element = document.createElement(tag);
  setAttributes(element, attributes);
  element.append(...children.flat().filter((child) => child != null && child !== false));
  return element;
}

function s(tag, attributes = {}, ...children) {
  const element = document.createElementNS(SVG_NS, tag);
  setAttributes(element, attributes);
  element.append(...children.flat().filter((child) => child != null && child !== false));
  return element;
}

function setAttributes(element, attributes) {
  for (const [key, value] of Object.entries(attributes)) {
    if (value == null || value === false) continue;
    if (key.startsWith("on")) element.addEventListener(key.slice(2), value);
    else if (key === "text") element.textContent = value;
    else element.setAttribute(key, value === true ? "" : value);
  }
}

async function fetchJson(path) {
  const response = await fetch(path);
  if (!response.ok) throw new Error(`${path}: ${response.status} ${response.statusText}`);
  return response.json();
}

function manifest(directory) {
  if (!manifests.has(directory)) manifests.set(directory, fetchJson(`${directory}/manifest.json`));
  return manifests.get(directory);
}

function report(run) {
  if (!reports.has(run.id)) reports.set(run.id, fetchJson(run.report));
  return reports.get(run.id);
}

function formatDate(iso) {
  return iso ? iso.replace("T", " ").replace(/:\d\dZ$/, " UTC") : "";
}

function shortDate(iso) {
  return iso ? iso.slice(5, 10) : "";
}

function percent(share, digits = 2) {
  return `${(share * 100).toFixed(digits)}%`;
}

function plural(count, noun) {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

function shortSha(sha) {
  return sha ? sha.slice(0, 10) : "unknown";
}

function commitLink(sha) {
  if (!sha) return h("span", { class: "muted", text: "unknown commit" });
  return h("a", {
    class: "mono",
    href: `https://github.com/${index.repository}/commit/${sha}`,
    text: shortSha(sha),
  });
}

function pairName(platforms) {
  return `${platforms[0]} – ${platforms[1]}`;
}

// Whether a run's images matched the baseline: "passed", "failed" or "unknown".
function comparison(run) {
  const failures = run.summary?.failures;
  if (failures == null) return "unknown";
  return failures > 0 ? "failed" : "passed";
}

const ICONS = {
  passed: "M3.5 8.5l3 3 6-7",
  failed: "M4.5 4.5l7 7m0-7l-7 7",
  unknown: "M4.5 8h7",
};

function statusBadge(status, label) {
  const text = label ?? { passed: "Passed", failed: "Failed", unknown: "No comparison" }[status];
  return h(
    "span",
    { class: `status ${status}` },
    s(
      "svg",
      { width: 16, height: 16, viewBox: "0 0 16 16", "aria-hidden": "true" },
      s("circle", { cx: 8, cy: 8, r: 7.25, fill: "none", stroke: "currentColor", "stroke-width": 1.5 }),
      s("path", { d: ICONS[status], fill: "none", stroke: "currentColor", "stroke-width": 1.75, "stroke-linecap": "round" }),
    ),
    text,
  );
}

function workflowText(run) {
  return run.conclusion ?? "in progress";
}

function showTooltip(event, lines) {
  tooltip.replaceChildren(...lines.map((line, i) => h("div", i === 0 ? { style: "font-weight:600" } : {}, line)));
  tooltip.hidden = false;
  const { innerWidth, innerHeight } = window;
  const rect = tooltip.getBoundingClientRect();
  const x = Math.min(event.clientX + 12, innerWidth - rect.width - 8);
  const y = Math.min(event.clientY + 12, innerHeight - rect.height - 8);
  tooltip.style.left = `${x}px`;
  tooltip.style.top = `${y}px`;
}

function hideTooltip() {
  tooltip.hidden = true;
}

// Charts

const FAILURES_CHART = { width: 1320, height: 200, left: 36, right: 12, top: 12, bottom: 26 };
const PAIR_CHART = { width: 430, height: 200, left: 48, right: 12, top: 12, bottom: 26 };

function niceMax(value) {
  if (value <= 0) return 1;
  const magnitude = 10 ** Math.floor(Math.log10(value));
  for (const step of [1, 2, 2.5, 5, 10]) {
    if (value <= step * magnitude) return step * magnitude;
  }
  return 10 * magnitude;
}

function axes(svg, chart, yMax, formatTick, runs, xOf, maxLabels) {
  const { width, height, left, right, top, bottom } = chart;
  for (let i = 0; i <= 4; i++) {
    const value = (yMax * i) / 4;
    const y = top + (height - top - bottom) * (1 - i / 4);
    svg.append(
      s("line", { x1: left, x2: width - right, y1: y, y2: y, stroke: "var(--grid)", "stroke-width": 1 }),
      s("text", { x: left - 6, y: y + 4, "text-anchor": "end" }, formatTick(value)),
    );
  }
  const every = Math.max(1, Math.ceil(runs.length / maxLabels));
  runs.forEach((run, i) => {
    if ((runs.length - 1 - i) % every !== 0) return;
    svg.append(s("text", { x: xOf(i), y: height - 8, "text-anchor": "middle" }, shortDate(run.created_at)));
  });
}

function failuresChart(runs) {
  const chart = FAILURES_CHART;
  const { width, height, left, right, top, bottom } = chart;
  const counts = runs.map((run) => run.summary?.failures ?? null);
  const yMax = niceMax(Math.max(1, ...counts.filter((count) => count != null)));
  const plotWidth = width - left - right;
  const band = plotWidth / Math.max(runs.length, 1);
  const barWidth = Math.max(2, Math.min(24, band - 2));
  const xOf = (i) => left + band * (i + 0.5);
  const yOf = (value) => top + (height - top - bottom) * (1 - value / yMax);
  const svg = s("svg", { viewBox: `0 0 ${width} ${height}`, role: "img", "aria-label": "Failing findings per run" });
  axes(svg, chart, yMax, (value) => (Number.isInteger(value) ? String(value) : ""), runs, xOf, 14);
  runs.forEach((run, i) => {
    const count = counts[i];
    const x = xOf(i) - barWidth / 2;
    const baseline = yOf(0);
    let mark;
    if (count == null) {
      mark = s("rect", { x, y: baseline - 3, width: barWidth, height: 3, rx: 1, fill: "var(--neutral-mark)" });
    } else if (count === 0) {
      mark = s("rect", { x, y: baseline - 2, width: barWidth, height: 2, rx: 1, fill: "var(--series-1)", opacity: 0.45 });
    } else {
      const y = yOf(count);
      const r = Math.min(4, barWidth / 2, baseline - y);
      const d = `M${x},${baseline}V${y + r}Q${x},${y} ${x + r},${y}H${x + barWidth - r}Q${x + barWidth},${y} ${x + barWidth},${y + r}V${baseline}Z`;
      mark = s("path", { d, fill: "var(--series-1)" });
    }
    const hit = s("rect", {
      x: xOf(i) - band / 2,
      y: top,
      width: band,
      height: height - top - bottom,
      fill: "transparent",
      style: "cursor:pointer",
      onmousemove: (event) =>
        showTooltip(event, [
          formatDate(run.created_at),
          count == null ? "No comparison report" : plural(count, "failing finding"),
          run.summary?.notices != null ? plural(run.summary.notices, "notice") : null,
          `Workflow: ${workflowText(run)}`,
        ].filter(Boolean)),
      onmouseleave: hideTooltip,
      onclick: () => (location.hash = `#/run/${run.id}`),
    });
    svg.append(mark, hit);
  });
  return h(
    "div",
    { class: "card chart" },
    h("h3", { text: "Failing findings per run" }),
    h("p", { class: "caption", text: "Images that changed from the baseline, and platform pairs that grew apart. Gray marks runs without a report." }),
    svg,
  );
}

// One panel per platform pair, on a shared scale, so pairs that differ by the same amount don't
// hide each other. Hovering one panel shows the same run in all of them.
function sharesChart(runs) {
  const chart = PAIR_CHART;
  const { width, height, left, right, top, bottom } = chart;
  const pairs = [...new Set(runs.flatMap((run) => (run.summary?.platform_pairs ?? []).map((pair) => pairName(pair.platforms))))].sort();
  const card = h(
    "div",
    { class: "card chart" },
    h("h3", { text: "Pixels that differ between platforms" }),
    h("p", { class: "caption", text: "For each pair of platforms, the mean over all images of the share of pixels that differ by more than the cross-platform tolerance." }),
  );
  if (pairs.length === 0) {
    card.append(h("p", { class: "empty", text: "No run has compared platforms yet." }));
    return card;
  }
  const values = runs.map((run) => {
    const byPair = new Map((run.summary?.platform_pairs ?? []).map((pair) => [pairName(pair.platforms), pair.mean_share]));
    return pairs.map((pair) => byPair.get(pair) ?? null);
  });
  const yMax = niceMax(Math.max(0.0001, ...values.flat().filter((value) => value != null)));
  const plotWidth = width - left - right;
  const xOf = (i) => (runs.length === 1 ? left + plotWidth / 2 : left + (plotWidth * i) / (runs.length - 1));
  const yOf = (value) => top + (height - top - bottom) * (1 - value / yMax);

  const panels = pairs.map((pair, p) => {
    const color = SERIES[p % SERIES.length];
    const svg = s("svg", { viewBox: `0 0 ${width} ${height}`, role: "img", "aria-label": `Pixels that differ between ${pair}` });
    axes(svg, chart, yMax, (value) => percent(value, yMax < 0.02 ? 2 : 1), runs, xOf, 4);
    let d = "";
    let pen = false;
    values.forEach((row, i) => {
      const value = row[p];
      if (value == null) {
        pen = false;
        return;
      }
      d += `${pen ? "L" : "M"}${xOf(i).toFixed(1)},${yOf(value).toFixed(1)}`;
      pen = true;
    });
    svg.append(s("path", { d, fill: "none", stroke: color, "stroke-width": 2, "stroke-linejoin": "round", "stroke-linecap": "round" }));
    values.forEach((row, i) => {
      const isolated = row[p] != null && values[i - 1]?.[p] == null && values[i + 1]?.[p] == null;
      if (isolated) svg.append(s("circle", { cx: xOf(i), cy: yOf(row[p]), r: 4, fill: color, stroke: "var(--surface-1)", "stroke-width": 2 }));
    });
    const crosshair = s("line", { y1: top, y2: height - bottom, stroke: "var(--text-secondary)", "stroke-width": 1, visibility: "hidden" });
    const marker = s("circle", { r: 4.5, fill: color, stroke: "var(--surface-1)", "stroke-width": 2, visibility: "hidden" });
    const overlay = s("rect", { x: left, y: top, width: plotWidth, height: height - top - bottom, fill: "transparent", style: "cursor:pointer" });
    svg.append(crosshair, marker, overlay);
    const last = values.findLastIndex((row) => row[p] != null);
    const latest = last >= 0 ? percent(values[last][p], 2) : "–";
    return {
      svg,
      overlay,
      element: h("div", { class: "multiple" }, h("div", { class: "multiple-title" }, h("i", { style: `background:${color}` }), h("span", { text: pair }), h("span", { class: "muted", text: latest })), svg),
      show(i) {
        crosshair.setAttribute("x1", xOf(i));
        crosshair.setAttribute("x2", xOf(i));
        crosshair.setAttribute("visibility", "visible");
        const value = values[i][p];
        marker.setAttribute("visibility", value == null ? "hidden" : "visible");
        if (value != null) {
          marker.setAttribute("cx", xOf(i));
          marker.setAttribute("cy", yOf(value));
        }
      },
      hide() {
        crosshair.setAttribute("visibility", "hidden");
        marker.setAttribute("visibility", "hidden");
      },
    };
  });

  for (const panel of panels) {
    const nearest = (event) => {
      const point = panel.svg.createSVGPoint();
      point.x = event.clientX;
      point.y = event.clientY;
      const { x } = point.matrixTransform(panel.svg.getScreenCTM().inverse());
      let best = 0;
      runs.forEach((_, i) => {
        if (Math.abs(xOf(i) - x) < Math.abs(xOf(best) - x)) best = i;
      });
      return best;
    };
    panel.overlay.addEventListener("mousemove", (event) => {
      const i = nearest(event);
      panels.forEach((other) => other.show(i));
      showTooltip(event, [
        formatDate(runs[i].created_at),
        ...pairs.map((pair, p) => `${pair}: ${values[i][p] == null ? "–" : percent(values[i][p], 3)}`),
      ]);
    });
    panel.overlay.addEventListener("mouseleave", () => {
      panels.forEach((other) => other.hide());
      hideTooltip();
    });
    panel.overlay.addEventListener("click", (event) => (location.hash = `#/run/${runs[nearest(event)].id}`));
  }
  card.append(h("div", { class: "multiples" }, panels.map((panel) => panel.element)));
  return card;
}

// Views

function overview() {
  const runs = index.runs;
  const latestRun = runs[0];
  const chronological = [...runs].reverse();
  const baselineRun = runs.find((run) => run.id === index.baseline?.run);
  const tiles = h(
    "div",
    { class: "tiles" },
    h(
      "div",
      { class: "card tile" },
      h("div", { class: "label", text: "Newest run" }),
      latestRun
        ? [
            h("div", { class: "value" }, statusBadge(comparison(latestRun))),
            h("div", {}, h("a", { href: `#/run/${latestRun.id}`, text: formatDate(latestRun.created_at) }), " · ", commitLink(latestRun.head_sha)),
            h("div", { class: "muted", text: `Workflow: ${workflowText(latestRun)}` }),
          ]
        : h("div", { class: "value", text: "None" }),
    ),
    h(
      "div",
      { class: "card tile" },
      h("div", { class: "label", text: "Baseline" }),
      index.baseline
        ? [
            h("div", { class: "value" }, h("a", { href: `#/images?source=baseline`, text: `Run ${index.baseline.run}` })),
            h("div", { class: "muted", text: baselineRun ? `Carried forward by the run of ${formatDate(baselineRun.created_at)}` : "" }),
            h("div", { class: "muted", text: Object.keys(index.baseline.sets).join(", ") }),
          ]
        : h("div", { class: "value", text: "None yet" }),
    ),
    h(
      "div",
      { class: "card tile" },
      h("div", { class: "label", text: "Runs on this site" }),
      h("div", { class: "value", text: String(runs.length) }),
      h("div", { class: "muted", text: `${runs.filter((run) => comparison(run) === "failed").length} failed the comparison` }),
    ),
  );
  if (runs.length === 0) return [h("h1", { text: "Runs" }), tiles];

  const table = h(
    "div",
    { class: "table-wrap" },
    h(
      "table",
      {},
      h("thead", {}, h("tr", {}, ["Started", "Commit", "Comparison", "Failures", "Notices", "Workflow", ""].map((title, i) => h("th", { class: i === 3 || i === 4 ? "number" : null, text: title })))),
      h(
        "tbody",
        {},
        runs.map((run) =>
          h(
            "tr",
            {},
            h("td", {}, h("a", { href: `#/run/${run.id}`, text: formatDate(run.created_at) })),
            h("td", {}, commitLink(run.head_sha)),
            h("td", {}, statusBadge(comparison(run))),
            h("td", { class: "number", text: run.summary?.failures ?? "–" }),
            h("td", { class: "number", text: run.summary?.notices ?? "–" }),
            h("td", { text: workflowText(run) }),
            h("td", {}, h("a", { href: run.url, text: "GitHub" })),
          ),
        ),
      ),
    ),
  );
  return [
    h("h1", { text: "Runs" }),
    h("p", { class: "muted", text: "Daily renders of the GPUI scene catalog on Linux, macOS and Windows, compared with a baseline and with each other." }),
    tiles,
    h("div", { class: "charts" }, failuresChart(chronological), sharesChart(chronological)),
    h("h2", { text: "History" }),
    table,
  ];
}

const FINDINGS = {
  platform_missing: (f) => [f.platform, "No images from this platform"],
  platform_added: (f) => [f.platform, "Not in the baseline"],
  image_changed: (f) => [`${f.platform} · ${f.file}`, `${plural(f.differing_pixels, "pixel")} changed, by up to ${f.max_channel_difference}`],
  image_resized: (f) => [`${f.platform} · ${f.file}`, `${f.current[0]}×${f.current[1]} instead of ${f.baseline[0]}×${f.baseline[1]}`],
  image_added: (f) => [`${f.platform} · ${f.file}`, "New image"],
  image_removed: (f) => [`${f.platform} · ${f.file}`, "No longer rendered"],
  platforms_diverged: (f) => [`${pairName(f.platforms)} · ${f.file}`, `Differ in ${percent(f.current_share)} of pixels, up from ${percent(f.baseline_share)}`],
  platforms_converged: (f) => [`${pairName(f.platforms)} · ${f.file}`, `Differ in ${percent(f.current_share)} of pixels, down from ${percent(f.baseline_share)}`],
};

function describeFinding(finding) {
  return (FINDINGS[finding.kind] ?? ((f) => [f.kind, ""]))(finding);
}

// The label `compare_scenes` gave an image it saved, from `<stem>.<label>.png`.
function imageLabel(path) {
  const name = path.split("/").pop().replace(/\.png$/, "");
  return name.slice(name.lastIndexOf(".") + 1);
}

function findingCard(run, finding, open) {
  const [title, description] = describeFinding(finding);
  const images = (finding.images ?? []).map((path) => ({ label: imageLabel(path), src: `data/runs/${run.id}/${path}` }));
  const heading = () => [h("strong", { text: title }), h("span", { class: "muted", text: ` · ${description}` })];
  if (images.length < 2) return h("div", { class: "card finding" }, heading());
  const card = h("details", { class: "card finding", open }, h("summary", {}, heading()));
  if (!run.images) {
    card.append(h("p", { class: "muted", text: "This run's images are no longer on the site." }));
    return card;
  }
  const tolerance = finding.kind.startsWith("platforms_") ? 32 : 2;
  const show = () => {
    if (card.open && card.childElementCount === 1) {
      card.append(viewer({ a: images[0], b: images[1], extras: images.slice(2), mode: "side", tolerance }));
    }
  };
  card.addEventListener("toggle", show);
  if (open) queueMicrotask(show);
  return card;
}

async function runView(id) {
  const run = index.runs.find((run) => String(run.id) === id);
  if (!run) return [h("h1", { text: `Run ${id}` }), h("p", { class: "empty", text: "This run isn't on the site." })];
  const header = [
    h("h1", {}, `Run of ${formatDate(run.created_at)} `),
    h("p", {}, statusBadge(comparison(run)), " · ", commitLink(run.head_sha), ` · workflow ${workflowText(run)} · `, h("a", { href: run.url, text: "GitHub run" })),
  ];
  if (!run.report) return [...header, h("p", { class: "empty", text: "This run has no comparison report." })];
  const data = await report(run);

  const platforms = [...new Set([...Object.keys(data.baseline), ...Object.keys(data.current)])].sort();
  const describeSet = (set) =>
    set ? [commitLink(set.commit), set.runner ? ` · ${set.runner.image_os} ${set.runner.image_version}` : ""] : h("span", { class: "muted", text: "none" });
  const sets = h(
    "div",
    { class: "table-wrap" },
    h(
      "table",
      {},
      h("thead", {}, h("tr", {}, h("th", { text: "Platform" }), h("th", { text: "Baseline" }), h("th", { text: "This run" }))),
      h("tbody", {}, platforms.map((platform) => h("tr", {}, h("td", { text: platform }), h("td", {}, describeSet(data.baseline[platform])), h("td", {}, describeSet(data.current[platform]))))),
    ),
  );

  const failures = data.findings.filter((finding) => finding.failure);
  const notices = data.findings.filter((finding) => !finding.failure);
  const pairs = (data.platform_pairs ?? []).filter((pair) => Object.keys(pair.images).length > 0);
  const failuresHeading = h("h2", { text: failures.length ? plural(failures.length, "failure") : "No failures" });
  const noticesHeading = h("h2", { text: plural(notices.length, "notice") });
  const pairSections = pairs.map((pair) => pairTable(run, pair));
  const jump = (label, target) => h("button", { onclick: () => target.scrollIntoView({ behavior: "smooth" }), text: label });

  const sections = [];
  if (Object.keys(data.baseline).length === 0) {
    sections.push(h("p", { class: "card", text: data.baseline_note ?? "No baseline was available for comparison." }));
  }
  sections.push(
    h(
      "div",
      { class: "jump" },
      h("span", { class: "muted", text: "Jump to" }),
      jump(failuresHeading.textContent, failuresHeading),
      notices.length ? jump(noticesHeading.textContent, noticesHeading) : null,
      pairs.map((pair, i) => jump(pairName(pair.platforms), pairSections[i][0])),
    ),
  );
  if (pairs.length) sections.push(pairSummary(data, pairs, pairSections));
  sections.push(failuresHeading, ...failures.map((finding, i) => findingCard(run, finding, i < 3)));
  if (notices.length) sections.push(noticesHeading, ...notices.map((finding) => findingCard(run, finding, false)));
  for (const section of pairSections) sections.push(...section);
  return [...header, sets, ...sections];
}

function mean(values) {
  return values.length ? values.reduce((total, value) => total + value, 0) / values.length : 0;
}

// How much each pair of platforms differs on average, and how many images moved by more than the
// margin that fails the comparison.
function pairSummary(data, pairs, pairSections) {
  const margin = data.thresholds.cross_platform_margin;
  return h(
    "div",
    {},
    h("h2", { text: "Platform pairs" }),
    h(
      "div",
      { class: "table-wrap" },
      h(
        "table",
        {},
        h(
          "thead",
          {},
          h(
            "tr",
            {},
            ["Pair", "Baseline mean", "This run mean", "Grew apart", "Grew together", ""].map((title, i) =>
              h("th", { class: i > 0 && i < 5 ? "number" : null, text: title }),
            ),
          ),
        ),
        h(
          "tbody",
          {},
          pairs.map((pair, i) => {
            const shares = Object.values(pair.images);
            const apart = shares.filter((share) => share.current > share.baseline + margin).length;
            const together = shares.filter((share) => share.current < share.baseline - margin).length;
            return h(
              "tr",
              {},
              h("td", { text: pairName(pair.platforms) }),
              h("td", { class: "number", text: percent(mean(shares.map((share) => share.baseline)), 3) }),
              h("td", { class: "number", text: percent(mean(shares.map((share) => share.current)), 3) }),
              h("td", { class: "number", text: `${apart} of ${shares.length}` }),
              h("td", { class: "number", text: `${together} of ${shares.length}` }),
              h("td", {}, h("button", { onclick: () => pairSections[i][0].scrollIntoView({ behavior: "smooth" }), text: "Images" })),
            );
          }),
        ),
      ),
    ),
  );
}

function pairTable(run, pair) {
  const rows = Object.entries(pair.images).sort(([, a], [, b]) => b.current - a.current);
  if (rows.length === 0) return [];
  const max = Math.max(...rows.map(([, shares]) => Math.max(shares.current, shares.baseline)), 0.0001);
  const isLatest = index.latest?.run === run.id;
  const body = h("tbody");
  const render = (limit) =>
    body.replaceChildren(
      ...rows.slice(0, limit).map(([file, shares]) => {
        const change = shares.current - shares.baseline;
        const link = isLatest
          ? h("a", { href: compareHash({ file, a: `latest:${pair.platforms[0]}`, b: `latest:${pair.platforms[1]}`, mode: "diff", tolerance: 32 }), text: file })
          : file;
        return h(
          "tr",
          {},
          h("td", { class: "mono" }, link),
          h("td", { class: "number", text: percent(shares.baseline, 3) }),
          h("td", { class: "number" }, h("span", { class: "share-bar", style: `width:${Math.max(1, (shares.current / max) * 120)}px` }), percent(shares.current, 3)),
          h("td", { class: "number", text: `${change >= 0 ? "+" : "−"}${percent(Math.abs(change), 3)}` }),
        );
      }),
    );
  render(15);
  const more =
    rows.length > 15
      ? h("button", { onclick: (event) => (render(rows.length), event.target.remove()), text: `Show all ${rows.length} images` })
      : null;
  return [
    h("h2", { text: `${pairName(pair.platforms)}: pixels that differ` }),
    h(
      "div",
      { class: "table-wrap" },
      h(
        "table",
        {},
        h("thead", {}, h("tr", {}, h("th", { text: "Image" }), h("th", { class: "number", text: "Baseline" }), h("th", { class: "number", text: "This run" }), h("th", { class: "number", text: "Change" }))),
        body,
      ),
    ),
    more && h("p", {}, more),
  ];
}

function sources() {
  const result = [];
  for (const [kind, entry] of [["latest", index.latest], ["baseline", index.baseline]]) {
    if (!entry) continue;
    for (const [os, directory] of Object.entries(entry.sets)) result.push({ id: `${kind}:${os}`, kind, os, directory });
  }
  return result;
}

function sourceLabel(source) {
  return `${source.os} (${source.kind === "latest" ? `run ${index.latest.run}` : "baseline"})`;
}

async function imagesView(params) {
  const kind = params.get("source") === "baseline" ? "baseline" : "latest";
  const entry = index[kind];
  const heading = h("h1", { text: kind === "latest" ? "Newest images" : "Baseline images" });
  if (!entry) return [heading, h("p", { class: "empty", text: "There are no images yet." })];
  const platforms = Object.keys(entry.sets).sort();
  const loaded = await Promise.all(platforms.map((os) => manifest(entry.sets[os])));
  const scenes = new Map();
  const images = new Map();
  loaded.forEach((manifest) => {
    for (const scene of manifest.scenes) if (!scenes.has(scene.name)) scenes.set(scene.name, scene);
    for (const image of manifest.images) if (!images.has(image.file)) images.set(image.file, image);
  });
  const scales = [...new Set([...images.values()].map((image) => image.scale))].sort((a, b) => a - b);
  const backdrops = [...new Set([...images.values()].map((image) => image.backdrop))].sort();
  const scene = params.get("scene") ?? "";
  const scale = params.get("scale") ?? String(scales[0] ?? "");
  const backdrop = params.get("backdrop") ?? "";

  const update = (key, value) => {
    const next = new URLSearchParams(params);
    if (value === "") next.delete(key);
    else next.set(key, value);
    location.hash = `#/images?${next}`;
  };
  const select = (key, value, options) =>
    h(
      "select",
      { onchange: (event) => update(key, event.target.value) },
      options.map(([optionValue, label]) => h("option", { value: optionValue, selected: optionValue === value, text: label })),
    );
  const filters = h(
    "div",
    { class: "filters" },
    h("label", {}, "Images", select("source", kind, [["latest", `Newest (run ${index.latest?.run ?? "–"})`], ["baseline", `Baseline (run ${index.baseline?.run ?? "–"})`]])),
    h("label", {}, "Scene", select("scene", scene, [["", "All"], ...[...scenes.keys()].map((name) => [name, name])])),
    h("label", {}, "Scale", select("scale", scale, [["", "All"], ...scales.map((value) => [String(value), `${value}x`])])),
    h("label", {}, "Backdrop", select("backdrop", backdrop, [["", "All"], ...backdrops.map((value) => [value, value])])),
  );

  const groups = [];
  for (const [name, info] of scenes) {
    if (scene && name !== scene) continue;
    const files = [...images.values()].filter(
      (image) => image.scene === name && (!scale || String(image.scale) === scale) && (!backdrop || image.backdrop === backdrop),
    );
    if (files.length === 0) continue;
    groups.push(
      h(
        "section",
        { class: "scene" },
        h("h2", { text: name }),
        h("p", { text: info.description }),
        h(
          "div",
          { class: "variants" },
          files.map((image) =>
            h(
              "div",
              { class: "variant" },
              h("div", { class: "variant-label", text: `${image.frame} · ${image.scale}x · ${image.backdrop}` }),
              h(
                "div",
                { class: "platforms" },
                platforms.map((os, i) => {
                  const other = platforms[(i + 1) % platforms.length];
                  const hash = compareHash({ file: image.file, a: `${kind}:${os}`, b: platforms.length > 1 ? `${kind}:${other}` : `${kind}:${os}`, mode: "side" });
                  return h(
                    "figure",
                    {},
                    h("a", { href: hash }, h("img", { class: "thumb", loading: "lazy", src: `${entry.sets[os]}/${image.file}`, alt: `${image.file} on ${os}` })),
                    h("figcaption", { text: os }),
                  );
                }),
              ),
            ),
          ),
        ),
      ),
    );
  }
  return [heading, filters, ...(groups.length ? groups : [h("p", { class: "empty", text: "No images match." })])];
}

function compareHash({ file, a, b, mode, tolerance }) {
  const params = new URLSearchParams({ file, a, b });
  if (mode) params.set("mode", mode);
  if (tolerance != null) params.set("tolerance", tolerance);
  return `#/compare?${params}`;
}

async function compareView(params) {
  const all = sources();
  const heading = h("h1", { text: "Compare images" });
  if (all.length === 0) return [heading, h("p", { class: "empty", text: "There are no images yet." })];
  const loaded = await Promise.all(all.map((source) => manifest(source.directory)));
  const files = [...new Set(loaded.flatMap((manifest) => manifest.images.map((image) => image.file)))].sort();
  const file = params.get("file") ?? files[0];
  const a = all.find((source) => source.id === params.get("a")) ?? all[0];
  const b =
    all.find((source) => source.id === params.get("b")) ??
    all.find((source) => source.kind === "baseline" && source.os === a.os) ??
    all.find((source) => source !== a) ??
    a;
  const sameOs = a.os === b.os;
  const tolerance = Number(params.get("tolerance") ?? (sameOs ? 2 : 32));
  const mode = params.get("mode") ?? "side";

  const go = (changes) => {
    location.hash = compareHash({ file, a: a.id, b: b.id, mode, tolerance, ...changes });
  };
  const sourceSelect = (current, key) =>
    h(
      "select",
      { onchange: (event) => go({ [key]: event.target.value }) },
      all.map((source) => h("option", { value: source.id, selected: source === current, text: sourceLabel(source) })),
    );
  const position = files.indexOf(file);
  const controls = h(
    "div",
    { class: "filters" },
    h(
      "label",
      {},
      "Image",
      h("select", { onchange: (event) => go({ file: event.target.value }) }, files.map((name) => h("option", { value: name, selected: name === file, text: name }))),
    ),
    h("button", { disabled: position <= 0, onclick: () => go({ file: files[position - 1] }), text: "←" }),
    h("button", { disabled: position >= files.length - 1, onclick: () => go({ file: files[position + 1] }), text: "→" }),
    h("label", {}, "A", sourceSelect(a, "a")),
    h("label", {}, "B", sourceSelect(b, "b")),
    h("button", { onclick: () => go({ a: b.id, b: a.id }), text: "Swap" }),
  );
  const present = (source) => loaded[all.indexOf(source)].images.some((image) => image.file === file);
  const missing = [a, b].filter((source) => !present(source));
  if (missing.length) {
    return [heading, controls, h("p", { class: "empty", text: `${missing.map(sourceLabel).join(" and ")} ${missing.length === 1 ? "has" : "have"} no ${file}.` })];
  }
  return [
    heading,
    controls,
    viewer({
      a: { label: sourceLabel(a), src: `${a.directory}/${file}` },
      b: { label: sourceLabel(b), src: `${b.directory}/${file}` },
      extras: [],
      mode,
      tolerance,
      onChange: (changes) => go(changes),
    }),
  ];
}

// The image viewer: side by side, a swipe between two images, blinking between them, or the
// pixels that differ, computed here the way `compare_images` does.

const MODES = [
  ["side", "Side by side"],
  ["swipe", "Swipe"],
  ["blink", "Blink"],
  ["diff", "Difference"],
];

const ZOOMS = ["fit", 1, 2, 4];

function viewer({ a, b, extras, mode, tolerance, onChange }) {
  let zoom = "fit";
  let currentMode = mode;
  let currentTolerance = tolerance;
  const stage = h("div", { class: "stage" });
  const stats = h("div", { class: "stats" });
  const modeButtons = MODES.map(([value, label]) =>
    h("button", {
      "aria-pressed": String(value === currentMode),
      onclick: () => {
        currentMode = value;
        onChange?.({ mode: value });
        modeButtons.forEach((button, i) => button.setAttribute("aria-pressed", String(MODES[i][0] === value)));
        draw();
      },
      text: label,
    }),
  );
  const zoomButtons = ZOOMS.map((value) =>
    h("button", {
      "aria-pressed": String(value === zoom),
      onclick: () => {
        zoom = value;
        zoomButtons.forEach((button, i) => button.setAttribute("aria-pressed", String(ZOOMS[i] === value)));
        draw();
      },
      text: value === "fit" ? "Fit" : `${value}×`,
    }),
  );
  const toleranceInput = h("input", {
    type: "number",
    min: 0,
    max: 255,
    value: currentTolerance,
    style: "width:64px",
    onchange: (event) => {
      currentTolerance = Number(event.target.value);
      onChange?.({ tolerance: currentTolerance });
      draw();
    },
  });
  const element = h(
    "div",
    { class: "viewer" },
    h(
      "div",
      { class: "controls" },
      h("span", { class: "segmented" }, modeButtons),
      h("span", { class: "segmented" }, zoomButtons),
      h("label", { class: "muted" }, "Tolerance ", toleranceInput),
    ),
    stage,
    stats,
  );

  let factor = 1;
  const fit = (naturalWidth) => {
    if (zoom !== "fit") return zoom;
    const available = stage.clientWidth - 2;
    return available > 0 ? Math.min(1, available / naturalWidth) : 1;
  };
  const sized = (image) => {
    image.style.width = `${image.naturalWidth * factor}px`;
    image.style.height = `${image.naturalHeight * factor}px`;
    return image;
  };
  const load = (src) =>
    new Promise((resolve, reject) => {
      const image = new Image();
      image.onload = () => resolve(image);
      image.onerror = () => reject(new Error(`Could not load ${src}`));
      image.src = src;
    });
  const pane = (label, child) => h("div", { class: "pane" }, h("span", { text: label }), child);

  let generation = 0;
  async function draw() {
    const current = ++generation;
    stats.textContent = "";
    let images;
    try {
      images = await Promise.all([a, b, ...extras].map((entry) => load(entry.src)));
    } catch (error) {
      stage.replaceChildren(h("p", { class: "empty", text: error.message }));
      return;
    }
    if (current !== generation) return;
    const [imageA, imageB] = images;
    factor =
      currentMode === "side"
        ? fit(images.reduce((total, image) => total + image.naturalWidth, 0) + 8 * (images.length - 1))
        : fit(imageA.naturalWidth);
    const sameSize = imageA.naturalWidth === imageB.naturalWidth && imageA.naturalHeight === imageB.naturalHeight;
    if (currentMode === "side") {
      stage.replaceChildren(h("div", { class: "panes" }, [a, b, ...extras].map((entry, i) => pane(entry.label, sized(images[i].cloneNode())))));
    } else if (currentMode === "swipe") {
      const under = sized(imageB.cloneNode());
      const overImage = sized(imageA.cloneNode());
      const over = h("div", { class: "over" }, overImage);
      const handle = h("div", { class: "handle" });
      const swipe = h("div", { class: "swipe" }, under, over, handle);
      const at = (fraction) => {
        const width = under.getBoundingClientRect().width || imageB.naturalWidth * factor;
        over.style.width = `${fraction * width}px`;
        handle.style.left = `${fraction * width}px`;
      };
      swipe.addEventListener("mousemove", (event) => {
        const rect = swipe.getBoundingClientRect();
        at(Math.min(1, Math.max(0, (event.clientX - rect.left) / rect.width)));
      });
      stage.replaceChildren(pane(`${a.label} on the left, ${b.label} on the right. Move the pointer to swipe.`, swipe));
      requestAnimationFrame(() => at(0.5));
    } else if (currentMode === "blink") {
      const showing = h("span");
      const frame = h("div");
      let which = 0;
      const show = () => {
        frame.replaceChildren(sized((which === 0 ? imageA : imageB).cloneNode()));
        showing.textContent = `Showing ${which === 0 ? a.label : b.label}`;
      };
      show();
      const timer = setInterval(() => {
        if (!frame.isConnected || currentMode !== "blink" || current !== generation) {
          clearInterval(timer);
          return;
        }
        which = 1 - which;
        show();
      }, 700);
      stage.replaceChildren(h("div", { class: "pane" }, showing, frame));
    } else if (!sameSize) {
      stage.replaceChildren(
        h("p", { class: "empty", text: `The images have different sizes: ${imageA.naturalWidth}×${imageA.naturalHeight} and ${imageB.naturalWidth}×${imageB.naturalHeight}.` }),
      );
    } else {
      const result = difference(imageA, imageB, currentTolerance);
      result.canvas.style.width = `${imageA.naturalWidth * factor}px`;
      result.canvas.style.height = `${imageA.naturalHeight * factor}px`;
      stage.replaceChildren(pane(`Pixels that differ by more than ${currentTolerance} in magenta, over a dimmed ${a.label}`, result.canvas));
      stats.textContent = `${plural(result.differing, "pixel")} of ${result.total} differ (${percent(result.differing / result.total, 3)}), by up to ${result.max}.`;
    }
    if (currentMode !== "diff" && !sameSize) {
      stats.textContent = `The images have different sizes: ${imageA.naturalWidth}×${imageA.naturalHeight} and ${imageB.naturalWidth}×${imageB.naturalHeight}.`;
    }
  }
  draw();
  return element;
}

function pixels(image) {
  const canvas = document.createElement("canvas");
  canvas.width = image.naturalWidth;
  canvas.height = image.naturalHeight;
  const context = canvas.getContext("2d", { willReadFrequently: true });
  context.drawImage(image, 0, 0);
  return context.getImageData(0, 0, canvas.width, canvas.height).data;
}

function difference(imageA, imageB, tolerance) {
  const width = imageA.naturalWidth;
  const height = imageA.naturalHeight;
  const expected = pixels(imageA);
  const actual = pixels(imageB);
  const canvas = document.createElement("canvas");
  canvas.width = width;
  canvas.height = height;
  const context = canvas.getContext("2d");
  const output = context.createImageData(width, height);
  let differing = 0;
  let max = 0;
  for (let i = 0; i < expected.length; i += 4) {
    let channel = 0;
    for (let c = 0; c < 4; c++) channel = Math.max(channel, Math.abs(expected[i + c] - actual[i + c]));
    if (channel > tolerance) {
      differing++;
      max = Math.max(max, channel);
      output.data.set([255, 0, 255, 255], i);
    } else {
      const gray = Math.floor((expected[i] + expected[i + 1] + expected[i + 2]) / 12);
      output.data.set([gray, gray, gray, 255], i);
    }
  }
  context.putImageData(output, 0, 0);
  return { canvas, differing, total: width * height, max };
}

// Routing

async function render() {
  hideTooltip();
  const [path, query] = location.hash.replace(/^#/, "").split("?");
  const segments = path.split("/").filter(Boolean);
  const params = new URLSearchParams(query ?? "");
  const route = segments[0] ?? "overview";
  for (const link of document.querySelectorAll("nav a")) {
    link.classList.toggle("active", link.dataset.route === (route === "run" ? "overview" : route));
  }
  try {
    let content;
    if (route === "run" && segments[1]) content = await runView(segments[1]);
    else if (route === "images") content = await imagesView(params);
    else if (route === "compare") content = await compareView(params);
    else content = overview();
    main.replaceChildren(...content.flat().filter(Boolean));
  } catch (error) {
    main.replaceChildren(h("p", { class: "empty", text: `Could not show this page: ${error.message}` }));
    console.error(error);
  }
}

async function start() {
  try {
    index = await fetchJson("data/index.json");
  } catch (error) {
    main.replaceChildren(h("p", { class: "empty", text: `Could not load the site's data: ${error.message}` }));
    return;
  }
  document.getElementById("generated").textContent = `Updated ${formatDate(index.generated_at)}`;
  window.addEventListener("hashchange", render);
  render();
}

start();
