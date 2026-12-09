import { octokit } from "./octokit";

export type Contributor = {
  handle: string;
  avatar: string;
  url: string;
};

type GitHubAccount = {
  type?: string;
  login?: string;
  avatar_url?: string;
  html_url?: string;
};

let gpuiContributors: Promise<Contributor[]> | undefined;
let zedContributors: Promise<Contributor[]> | undefined;

export function getGpuiContributors() {
  // The static build renders this list on several pages.
  return (gpuiContributors ??= loadGpuiContributors().catch((error) => {
    console.error("Failed to load GPUI contributors:", error);
    return [];
  }));
}

export function getZedContributors() {
  return (zedContributors ??= loadZedContributors().catch((error) => {
    console.error("Failed to load Zed contributors:", error);
    return [];
  }));
}

async function loadGpuiContributors(): Promise<Contributor[]> {
  const { data: commits } = await octokit.rest.repos.listCommits({
    owner: "zed-industries",
    repo: "zed",
    // GPUI's existing contributor history is still in the Zed repository.
    path: "crates/gpui",
    per_page: 50,
  });

  return collectContributors(commits.map(({ author }) => author));
}

async function loadZedContributors(): Promise<Contributor[]> {
  const { data } = await octokit.rest.repos.listContributors({
    owner: "zed-industries",
    repo: "zed",
    per_page: 50,
  });

  return collectContributors(data);
}

function collectContributors(
  accounts: (GitHubAccount | null)[],
): Contributor[] {
  const authors = new Map<string, Contributor>();
  for (const account of accounts) {
    if (account?.type !== "User") continue;
    const { login, avatar_url, html_url } = account;
    if (!login || !avatar_url || !html_url || authors.has(login)) continue;
    const avatar = new URL(avatar_url);
    avatar.searchParams.set("s", "64");
    authors.set(login, {
      handle: login,
      avatar: avatar.href,
      url: html_url,
    });
  }
  return [...authors.values()];
}
