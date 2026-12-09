import react from "@astrojs/react";
import tailwindcss from "@tailwindcss/vite";
import { defineConfig, passthroughImageService } from "astro/config";
import pagefind from "astro-pagefind";
import rehypePrettyCode from "rehype-pretty-code";
import rehypeSlug from "rehype-slug";
import { remarkGpuiDocs } from "./src/lib/gpui-docs.mjs";
import { rehypeHeadingPermalinks } from "./src/lib/rehype-heading-permalinks.mjs";

/** @type {import('rehype-pretty-code').Options} */
const rehypePrettyCodeOptions = {
  theme: { light: "light-plus", dark: "one-dark-pro" },
  keepBackground: false,
};

// https://astro.build/config
export default defineConfig({
  devToolbar: { enabled: false },
  redirects: {
    "/get-started/": { status: 301, destination: "/docs/" },
    "/docs/quick-start/": { status: 301, destination: "/docs/" },
    "/examples/": { status: 301, destination: "/docs/examples/" },
  },
  integrations: [
    react(),
    pagefind({ indexConfig: { include_characters: ["_"] } }),
  ],
  image: { service: passthroughImageService() },
  vite: {
    plugins: [tailwindcss()],
  },
  markdown: {
    // Disable Astro's built-in Shiki highlighting in favor of rehype-pretty-code,
    // matching the original Next.js setup. GitHub Flavored Markdown (tables, etc.)
    // is enabled by default.
    syntaxHighlight: false,
    remarkPlugins: [remarkGpuiDocs],
    rehypePlugins: [
      rehypeSlug,
      rehypeHeadingPermalinks,
      [rehypePrettyCode, rehypePrettyCodeOptions],
    ],
  },
});
