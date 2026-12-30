import type { Metadata } from "next"

export const SITE_URL = "https://crab.build"
export const SITE_NAME = "Crab"
export const CONTACT_URL =
  "https://docs.google.com/forms/d/e/1FAIpQLScK1w9hzDAZwOaMl7YxJY4tq-izcP0O7tfSncqac1VBzcv3Cw/viewform?usp=dialog"
export const SITE_TITLE = "Crab — Git for large files at any scale"
export const SITE_DESCRIPTION =
  "Crab Server hosts Git repositories on your object storage. Version models and datasets with Git LFS and Xet, query Iceberg tables and publish packages."
export const CRAB_LOGO_PATH = "/crab.optimized.svg"

interface PageMetadataOptions {
  title: string
  description: string
  path: string
  absoluteTitle?: boolean
  article?: {
    publishedTime: string
    authors: string[]
    section?: string
    tags?: string[]
  }
  image?: {
    openGraph: string
    twitter: string
    alt: string
  }
}

export function createPageMetadata({
  title,
  description,
  path,
  absoluteTitle = false,
  article,
  image,
}: PageMetadataOptions): Metadata {
  const sharedOpenGraph = {
    title,
    description,
    url: path,
    siteName: SITE_NAME,
    locale: "en_US",
    images: [
      {
        url: image?.openGraph ?? "/opengraph-image",
        width: 1200,
        height: 630,
        alt: image?.alt ?? SITE_TITLE,
      },
    ],
  }

  return {
    title: absoluteTitle ? { absolute: title } : title,
    description,
    alternates: { canonical: path },
    openGraph: article
      ? {
          ...sharedOpenGraph,
          type: "article",
          publishedTime: article.publishedTime,
          authors: article.authors,
          section: article.section,
          tags: article.tags,
        }
      : { ...sharedOpenGraph, type: "website" },
    twitter: {
      card: "summary_large_image",
      title,
      description,
      images: [
        {
          url: image?.twitter ?? "/twitter-image",
          alt: image?.alt ?? SITE_TITLE,
        },
      ],
    },
  }
}
