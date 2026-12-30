import type { MetadataRoute } from "next"
import { blogSource } from "@/lib/blog-source"
import { librarySource } from "@/lib/library-source"
import { productKeys } from "@/lib/products"
import { SITE_URL } from "@/lib/metadata"
import { docPages } from "@/lib/source"

export default function sitemap(): MetadataRoute.Sitemap {
  const staticRoutes: MetadataRoute.Sitemap = [
    { url: `${SITE_URL}/`, changeFrequency: "weekly", priority: 1 },
    { url: `${SITE_URL}/server`, changeFrequency: "weekly", priority: 0.9 },
    ...productKeys.map((product) => ({
      url: `${SITE_URL}/${product}`,
      priority: 0.85,
    })),
    { url: `${SITE_URL}/about-us` },
    { url: `${SITE_URL}/auth` },
    { url: `${SITE_URL}/blog`, changeFrequency: "weekly", priority: 0.8 },
    { url: `${SITE_URL}/cache` },
    { url: `${SITE_URL}/changelog`, changeFrequency: "weekly" },
    { url: `${SITE_URL}/cli`, priority: 0.9 },
    { url: `${SITE_URL}/docs`, changeFrequency: "weekly", priority: 1 },
    { url: `${SITE_URL}/integrations` },
    { url: `${SITE_URL}/library`, changeFrequency: "weekly", priority: 0.9 },
    { url: `${SITE_URL}/pricing` },
    { url: `${SITE_URL}/privacy` },
    { url: `${SITE_URL}/remote-services` },
    { url: `${SITE_URL}/spec/v1` },
    { url: `${SITE_URL}/terms-of-service` },
    { url: `${SITE_URL}/use-cases` },
  ]

  const docEntries: MetadataRoute.Sitemap = docPages.map((page) => ({
    url: `${SITE_URL}${page.url}`,
    changeFrequency: "weekly",
    priority: 0.8,
  }))

  const blogEntries: MetadataRoute.Sitemap = blogSource
    .getPages()
    .map((post) => ({
      url: `${SITE_URL}/blog/${post.slugs[0]}`,
      ...(post.data.date ? { lastModified: new Date(post.data.date) } : {}),
      changeFrequency: "monthly",
      priority: 0.7,
    }))

  const libraryEntries: MetadataRoute.Sitemap = librarySource
    .getPages()
    .map((guide) => ({
      url: `${SITE_URL}/library/${guide.slugs[0]}`,
      ...(guide.data.date ? { lastModified: new Date(guide.data.date) } : {}),
      changeFrequency: "monthly",
      priority: 0.8,
    }))

  return [...staticRoutes, ...blogEntries, ...libraryEntries, ...docEntries]
}

export const dynamic = "force-static"
