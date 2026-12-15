import { docPages } from "@/lib/source";
import { createSearchAPI } from "fumadocs-core/search/server";
import type { StructuredData } from "fumadocs-core/mdx-plugins";

const indexes = docPages.map((page) => ({
  title: page.data.title ?? "",
  description: page.data.description,
  url: page.url,
  id: page.url,
  structuredData: page.data.structuredData as StructuredData,
}));

export const { GET } = createSearchAPI("advanced", {
  indexes,
  search: {
    // Match all terms and rank product guides above incidental mentions in commands.
    threshold: 0,
    sortBy: ([, scoreA, a], [, scoreB, b]) =>
      Number(b.type === "page") - Number(a.type === "page") || scoreB - scoreA,
  },
});
