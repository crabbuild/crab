import type { Metadata } from "next"
import { notFound } from "next/navigation"
import { isValidElement, type ReactElement, type ReactNode } from "react"

import { BlogArticle } from "@/components/blog/blog-article"
import { StructuredData } from "@/components/structured-data"
import { getBlogPost } from "@/lib/blog-posts"
import { blogSource } from "@/lib/blog-source"
import { createPageMetadata } from "@/lib/metadata"
import { createArticleStructuredData } from "@/lib/structured-data"
import { getMDXComponents } from "@/mdx-components"

export function generateStaticParams() {
  return blogSource.getPages().map((page) => ({
    slug: page.slugs[0],
  }))
}

export async function generateMetadata({
  params,
}: {
  params: Promise<{ slug: string }>
}): Promise<Metadata> {
  const { slug } = await params
  const page = blogSource.getPage([slug])
  const post = getBlogPost(slug)
  if (!page || !post) return {}

  return createPageMetadata({
    title: `${post.title} — Crab Blog`,
    description: post.description,
    path: `/blog/${slug}`,
    absoluteTitle: true,
    image: {
      openGraph: `/blog/${slug}/opengraph-image`,
      twitter: `/blog/${slug}/twitter-image`,
      alt: `${post.title} — Crab Blog`,
    },
    article: {
      publishedTime: new Date(post.date).toISOString(),
      authors: [post.author],
      section: post.category,
      tags: post.tags,
    },
  })
}

export default async function BlogPostPage({
  params,
}: {
  params: Promise<{ slug: string }>
}) {
  const { slug } = await params
  const page = blogSource.getPage([slug])
  const post = getBlogPost(slug)
  if (!page || !post) notFound()

  const MDX = page.data.body
  const structuredData = createArticleStructuredData({
    type: "BlogPosting",
    title: post.title,
    description: post.description,
    path: `/blog/${slug}`,
    imagePath: `/blog/${slug}/opengraph-image`,
    publishedTime: post.date,
    author: post.author,
    section: post.category,
    tags: post.tags,
    breadcrumbs: [{ name: "Blog", path: "/blog" }, { name: post.title }],
  })

  const toc = page.data.toc.map((item) => ({
    title: tocTitleToString(item.title),
    url: item.url,
    depth: item.depth,
  }))

  return (
    <>
      <StructuredData data={structuredData} />
      <BlogArticle
        post={post}
        toc={toc}
        feature={page.data.presentation === "feature"}
      >
        <MDX components={getMDXComponents({})} />
      </BlogArticle>
    </>
  )
}

function tocTitleToString(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") {
    return String(node)
  }
  if (Array.isArray(node)) return node.map(tocTitleToString).join("")
  if (!isValidElement(node)) return ""

  return tocTitleToString(
    (node as ReactElement<{ children?: ReactNode }>).props.children
  )
}
