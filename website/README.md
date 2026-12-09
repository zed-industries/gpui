# GPUI

A fast, productive UI framework for Rust from the creators of [Zed](https://zed.dev).

This site is built with [Astro](https://astro.build).

## Running locally

Run the commands below from `website/`.

The list of contributors is fetched from the GitHub API at build time. Without a
token you may hit GitHub's unauthenticated rate limit (the build still succeeds,
but the contributors list may be empty).

- Provide a GitHub token via a `.env` file (or your environment):

  ```
  GITHUB_PERSONAL_ACCESS_TOKEN=your_token_here
  ```

- Install dependencies: `pnpm install`
- Run the dev server: `pnpm dev`
- Build for production: `pnpm build`
- Preview the production build: `pnpm preview`

## GPUI WebAssembly demo

The homepage counter runs in its own iframe and starts only after you choose
**Run GPUI demo**. The code shown on the left is the Rust source the demo
actually compiles.

Install [rustup](https://rustup.rs/) and [Trunk](https://trunkrs.dev/), then run
`pnpm demo:build` before opening or refreshing the site. Trunk uses the demo's
pinned Rust toolchain and writes static assets to `public/demos/counter/`.
Astro copies those assets into a production build as-is. The site also builds
without Rust; it shows the example source and marks the live preview unavailable
when the assets aren't built.

The demo uses its own Cargo workspace and pins the GPUI crates from
`zed-industries/zed` so the site import does not also change the demo's
dependencies. It needs browser graphics support (WebGPU or WebGL2), but doesn't
require cross-origin isolation headers.

The demo embeds IBM Plex Sans from the same Zed revision. Its license is in
`demos/counter/fonts/OFL.txt` and ships alongside the demo bundle.

## GPUI docs

Astro renders `/docs/` from `../docs/src/` in this checkout. `SUMMARY.md`
supplies the chapter sidebar, and code excerpts come from
`../crates/gpui/examples/`. There is no separate docs download or mdBook build.

Run `pnpm test:docs` to build and verify the generated pages. If you edit one
of the Rust examples while the dev server is running, restart it to refresh
the excerpts.

Press `Cmd+K` (`Ctrl+K` on Windows/Linux) on a docs page to search. Pagefind
indexes the rendered docs during `pnpm build`. The dev server serves the most
recently built index, so run `pnpm build` again after changing docs content
to see those changes in local search results.
