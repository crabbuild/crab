import { PageLink } from "@/components/page-link"
import { HeroSurface } from "@/components/marketing/hero-surface"
import type { Metadata } from "next"
import { isValidElement } from "react"
import { notFound } from "next/navigation"
import Link from "next/link"
import { ArrowLeft, ArrowRight, Clock } from "lucide-react"
import { LibraryJump } from "@/components/library/library-jump"
import { KnowledgeCheck } from "@/components/library/knowledge-check"
import { StructuredData } from "@/components/structured-data"
import {
  getAdjacentPathGuides,
  getLibraryPath,
  getPathGuides,
  getRelatedGuides,
  type LibraryGuideMeta,
} from "@/lib/library"
import { formatBlogDate } from "@/lib/blog-date"
import { librarySource } from "@/lib/library-source"
import { getLibraryGuide, getLibraryGuides } from "@/lib/library-guides"
import { createPageMetadata } from "@/lib/metadata"
import { createArticleStructuredData } from "@/lib/structured-data"
import { cn } from "@/lib/utils"
import { getMDXComponents } from "@/mdx-components"

export function generateStaticParams() {
  return librarySource.getPages().map((page) => ({
    slug: page.slugs[0],
  }))
}

export async function generateMetadata({
  params,
}: {
  params: Promise<{ slug: string }>
}): Promise<Metadata> {
  const { slug } = await params
  const page = librarySource.getPage([slug])
  if (!page) return {}

  const { title, description } = page.data
  const post = getLibraryGuide(slug)

  return createPageMetadata({
    title: title ? `${title} — Crab Library` : "Crab Library",
    description:
      description ?? "Interactive learning guides from the Crab team.",
    path: `/library/${slug}`,
    absoluteTitle: true,
    image: {
      openGraph: `/library/${slug}/opengraph-image`,
      twitter: `/library/${slug}/twitter-image`,
      alt: title ? `${title} — Crab Library` : "Crab Library",
    },
    article: post
      ? {
          publishedTime: new Date(post.date).toISOString(),
          authors: [post.author.name],
          section: getLibraryPath(post.path).label,
          tags: post.tags,
        }
      : undefined,
  })
}

export default async function LibraryGuidePage({
  params,
}: {
  params: Promise<{ slug: string }>
}) {
  const { slug } = await params
  const page = librarySource.getPage([slug])
  const currentPost = getLibraryGuide(slug)

  if (!page || !currentPost) notFound()

  const MDX = page.data.body
  const allPosts = getLibraryGuides()
  const learningPath = getLibraryPath(currentPost.path)
  const pathPosts = getPathGuides(currentPost.path, allPosts)
  const adjacentPosts = getAdjacentPathGuides(currentPost, allPosts)
  const relatedPosts = getRelatedGuides(currentPost, allPosts)
  const outline = page.data.toc.filter((item) => item.depth === 2)
  const pathHref = `/library?path=${currentPost.path}#all-guides`
  const example = page.data._exports.heroExample
  const split = isValidElement(example)
  const centered =
    !split &&
    (currentPost.category === "Tutorial" || currentPost.path === "ml-workflows")
  const structuredData = createArticleStructuredData({
    type: "Article",
    title: currentPost.title,
    description: currentPost.description,
    path: `/library/${slug}`,
    imagePath: `/library/${slug}/opengraph-image`,
    publishedTime: currentPost.date,
    author: currentPost.author.name,
    section: learningPath.label,
    tags: currentPost.tags,
    breadcrumbs: [
      { name: "Learning library", path: "/library" },
      { name: currentPost.title },
    ],
  })

  return (
    <>
      <StructuredData data={structuredData} />
      <article className="relative border-b min-[1400px]:[&_.wide-article-visual]:relative min-[1400px]:[&_.wide-article-visual]:left-1/2 min-[1400px]:[&_.wide-article-visual]:max-w-5xl min-[1400px]:[&_.wide-article-visual]:-translate-x-1/2">
        <HeroSurface variant={split ? "split" : "guide"}>
          <div
            className={cn(
              split &&
                "site-width grid items-center gap-6 pb-1 md:py-10 lg:grid-cols-2 lg:gap-12"
            )}
          >
            <header
              className={cn(
                "mx-auto px-5 pt-8 pb-3 sm:px-8 md:pb-10",
                centered ? "max-w-5xl md:py-12 md:text-center" : "max-w-4xl",
                split && "mx-0 max-w-2xl px-0 sm:px-0 md:py-0"
              )}
            >
              <nav
                aria-label="Guide path"
                className={cn(
                  "flex flex-wrap items-center gap-x-3 gap-y-2 text-sm font-medium text-primary",
                  centered && "md:justify-center"
                )}
              >
                <Link
                  href="/library#all-guides"
                  className="inline-flex items-center gap-1 hover:underline"
                >
                  <ArrowLeft size={14} />
                  Library
                </Link>
                <span aria-hidden className="text-muted-foreground">
                  /
                </span>
                <Link href={pathHref} className="hover:underline">
                  {learningPath.label}
                </Link>
                <span className="font-mono text-xs text-muted-foreground">
                  {currentPost.pathOrder} of {pathPosts.length}
                </span>
              </nav>
              <h1 className="mt-5 text-[clamp(2rem,4vw,3.35rem)] leading-[1.08] font-bold tracking-[-.045em] text-balance [overflow-wrap:anywhere]">
                {currentPost.title}
              </h1>
              <p
                className={cn(
                  "mt-4 max-w-2xl text-lg leading-relaxed text-pretty text-muted-foreground",
                  centered && "md:mx-auto"
                )}
              >
                {page.data.description}
              </p>
              <div
                className={cn(
                  "mt-6 flex flex-wrap items-center gap-x-5 gap-y-3 text-sm font-medium",
                  centered && "md:justify-center"
                )}
              >
                <LibraryJump target={split ? "walkthrough" : "practice"} />
                <a
                  href={"#knowledge-check-" + slug}
                  className="text-primary hover:underline"
                >
                  Knowledge check
                </a>
                <span className="flex items-center gap-2 text-muted-foreground">
                  <Clock size={14} />
                  {currentPost.readingTimeMinutes} min · {currentPost.level}
                </span>
              </div>
            </header>
            {split && (
              <div
                className={cn(
                  "w-full max-w-2xl min-w-0 [&_#practice]:my-0 [&_#practice]:scroll-mt-24 [&_#practice]:bg-card [&_#practice]:shadow-lg [&_#practice]:shadow-sky-950/10",
                  currentPost.category === "Use Case" && "lg:-order-1"
                )}
              >
                {example}
              </div>
            )}
          </div>
        </HeroSurface>
        <div id="walkthrough" className="relative scroll-mt-16">
          <section className="mx-auto max-w-3xl min-w-0 px-4 pt-7 pb-12 sm:px-6 lg:px-8">
            <div className="mb-7 flex flex-wrap items-center justify-between gap-2 border-b pb-4 text-sm text-muted-foreground">
              <span>
                {currentPost.author.name} ·{" "}
                <time dateTime={currentPost.date}>
                  {formatBlogDate(currentPost.date)}
                </time>
              </span>
              <PageLink />
            </div>
            <aside
              aria-label="Guide overview and navigation"
              className="mb-7 min-[1580px]:absolute min-[1580px]:top-10 min-[1580px]:right-6 min-[1580px]:bottom-16 min-[1580px]:w-[14rem]"
            >
              <div className="min-[1580px]:sticky min-[1580px]:top-24 min-[1580px]:max-h-[calc(100svh-8rem)] min-[1580px]:overflow-auto">
                <details className="group text-sm">
                  <summary className="cursor-pointer font-semibold text-primary">
                    Guide outline and prerequisites
                  </summary>
                  <p className="mt-3 leading-6">{currentPost.outcome}</p>
                  <p className="mt-2 leading-6 text-muted-foreground">
                    {learningPath.audience}
                    {currentPost.diagramType && " · " + currentPost.diagramType}
                  </p>
                  {currentPost.prerequisites.length > 0 && (
                    <p className="mt-2 leading-6 text-muted-foreground">
                      <strong>Before you start</strong> ·{" "}
                      {currentPost.prerequisites.join(" · ")}
                    </p>
                  )}
                  <nav
                    aria-label="Sections"
                    className="mt-4 grid gap-3 border-l-2 pl-4"
                  >
                    {outline.map((item) => (
                      <a
                        key={item.url}
                        href={item.url}
                        className="text-primary hover:underline"
                      >
                        {item.title}
                      </a>
                    ))}
                  </nav>
                </details>
                <nav
                  aria-label={learningPath.label + " learning path"}
                  className="mt-8 hidden min-[1580px]:block"
                >
                  <p className="section-kicker">{learningPath.label}</p>
                  {pathPosts.map((post) => (
                    <Link
                      key={post.slug}
                      href={"/library/" + post.slug}
                      aria-current={post.slug === slug ? "page" : undefined}
                      className="mt-3 block text-sm leading-5 text-muted-foreground hover:underline aria-[current]:font-semibold aria-[current]:text-primary"
                    >
                      {post.pathOrder}. {post.title}
                    </Link>
                  ))}
                </nav>
              </div>
            </aside>
            <div className="prose-neutral dark:prose-invert mx-auto prose max-w-[44rem] prose-headings:scroll-mt-24 prose-img:rounded-lg [&_#practice]:scroll-mt-24">
              <MDX components={getMDXComponents({})} />
            </div>
            <div className="mt-10 flex flex-wrap gap-x-4 gap-y-2 text-sm [overflow-wrap:anywhere] text-primary">
              <Link
                href={`/library?category=${encodeURIComponent(currentPost.category)}#all-guides`}
                className="font-semibold hover:underline"
              >
                {currentPost.category}
              </Link>
              {Array.from(
                new Set([...currentPost.tags, ...currentPost.concepts])
              ).map((tag) => (
                <Link
                  key={tag}
                  href={`/library?tag=${encodeURIComponent(tag)}#all-guides`}
                  className="hover:underline"
                >
                  #{tag}
                </Link>
              ))}
            </div>
            <KnowledgeCheck
              key={slug}
              slug={slug}
              check={currentPost.knowledgeCheck}
            />
          </section>
        </div>
      </article>
      <section className="mx-auto max-w-5xl px-5 py-12 sm:px-8">
        <nav
          aria-label="Continue learning"
          className="grid gap-6 sm:grid-cols-2"
        >
          <Neighbor
            label="Previous"
            post={adjacentPosts.previous}
            href={pathHref}
            title={learningPath.label}
          />
          <Neighbor
            label="Next"
            post={adjacentPosts.next}
            href="/library#all-guides"
            title="Explore all guides"
          />
        </nav>
        {relatedPosts.length > 0 && (
          <div className="mt-10 border-t pt-6">
            <h2 className="section-kicker">Related guides</h2>
            {relatedPosts.map((post) => (
              <Link
                key={post.slug}
                href={"/library/" + post.slug}
                className="mt-4 flex items-center justify-between gap-3 text-sm font-semibold hover:text-primary"
              >
                {post.title}
                <ArrowRight size={16} className="shrink-0 text-primary" />
              </Link>
            ))}
          </div>
        )}
      </section>
    </>
  )
}

function Neighbor({
  label,
  post,
  href,
  title,
}: {
  label: string
  post?: LibraryGuideMeta
  href: string
  title: string
}) {
  return (
    <Link
      href={post ? "/library/" + post.slug : href}
      className="group rounded-xl bg-muted/50 p-5 hover:bg-muted"
    >
      <span className="text-sm font-semibold text-primary">{label}</span>
      <span className="mt-2 block font-semibold text-balance">
        {post?.title ?? title}
      </span>
      {post && (
        <span className="mt-2 block text-sm leading-6 text-muted-foreground">
          {post.outcome}
        </span>
      )}
    </Link>
  )
}
