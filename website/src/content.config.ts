import { defineCollection, z } from "astro:content";
import { glob } from "astro/loaders";
import pin from "../gpui-docs.json";
import { chapterId } from "./lib/gpui-docs.mjs";

const chapters = glob({
  base: "./.gpui-docs/docs/src",
  pattern: ["**/*.md", "!SUMMARY.md"],
  generateId: ({ entry }) => chapterId(entry),
});

const gpuiDocs = defineCollection({
  loader: {
    name: chapters.name,
    load: (context) =>
      chapters.load({
        ...context,
        // A Rust snippet can change even when its chapter's Markdown doesn't.
        generateDigest: (content) =>
          context.generateDigest([pin.commit, content]),
      }),
  },
  schema: z.object({
    title: z.string().min(1),
    description: z.string().min(1),
  }),
});

export const collections = { gpuiDocs };
