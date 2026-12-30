import { SurveyReview } from "@/app/diagrams/survey-review"
import { GuidePicker } from "@/components/marketing/guide-picker"
import { PageLink } from "@/components/page-link"
import { CoastalHero } from "@/components/marketing/coastal-hero"
import { PathTrace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { ArrowLeft } from "lucide-react"
import Link from "next/link"
import Image from "next/image"
import type { ReactNode } from "react"

import {
  FeatureArticleRail,
  type FeatureArticleTocItem,
} from "@/components/blog/feature-article-rail"
import { LargeFileScaleExplorer } from "@/components/blog/large-file-scale-explorer"
import { PostByline, PostPreview } from "@/components/blog/post-preview"
import { MarketingLayout } from "@/components/marketing-layout"
import { getBlogPosts, type BlogPostMeta } from "@/lib/blog-posts"

export function BlogArticle({
  post,
  toc,
  feature,
  children,
}: {
  post: BlogPostMeta
  toc: FeatureArticleTocItem[]
  feature: boolean
  children: ReactNode
}) {
  const related = getBlogPosts()
    .filter((item) => item.slug !== post.slug)
    .slice(0, 2)
  return (
    <MarketingLayout>
      <article className="overflow-clip">
        <CoastalHero>
          <header>
            <div className="site-width grid items-center gap-9 py-10 lg:grid-cols-[1.12fr_1fr] lg:gap-16 lg:py-14">
              <div>
                <Link
                  href="/blog"
                  className="mb-7 inline-flex items-center gap-2 text-sm font-semibold hover:text-primary"
                >
                  <ArrowLeft size={16} />
                  Crab Blog
                </Link>
                <PostByline post={post} />
                <h1 className="site-title mt-3 text-balance">{post.title}</h1>
                <p className="site-intro">{post.description}</p>
                <div className="mt-5 flex flex-wrap items-center gap-x-5">
                  <p className="text-sm font-semibold">
                    {post.author}{" "}
                    <span className="ml-2 font-normal text-muted-foreground">
                      · {post.level}
                    </span>
                  </p>
                  <PageLink />
                </div>
              </div>
              {post.cover && (
                <Image
                  src={post.cover}
                  alt=""
                  width={1120}
                  height={590}
                  loading="eager"
                  className="w-full rounded-xl"
                />
              )}
            </div>
          </header>
        </CoastalHero>
        {feature && (
          <div className="site-width [&>figure]:shadow-none">
            <LargeFileScaleExplorer />
          </div>
        )}
        <div
          data-feature-article
          className="site-width grid items-start justify-center gap-5 py-10 lg:grid-cols-[13rem_minmax(0,1fr)] lg:gap-14 lg:py-16"
        >
          <aside className="min-w-0 lg:sticky lg:top-24 lg:max-h-[calc(100svh-7rem)] lg:overflow-auto">
            <FeatureArticleRail items={toc} />
          </aside>
          <div className="min-w-0">
            <div className="feature-blog-prose prose-neutral dark:prose-invert prose max-w-none prose-headings:scroll-mt-24 prose-img:rounded-xl">
              {children}
            </div>
            <div className="mx-auto mt-10 max-w-3xl">
              <PathTrace
                {...(feature
                  ? traces.pointer
                  : post.tags.includes("playground")
                    ? traces.survey
                    : traces.team)}
              />
            </div>
            {!feature && (
              <section className="mx-auto mt-12 max-w-3xl border-t pt-8">
                {post.tags.includes("playground") ? (
                  <>
                    <h2 className="mb-5 text-2xl font-bold">
                      Repair the survey in this example
                    </h2>
                    <SurveyReview />
                    <Link
                      className="mt-5 inline-block font-semibold text-primary hover:underline"
                      href="/docs/server/quickstart"
                    >
                      Try the full Playground walkthrough →
                    </Link>
                  </>
                ) : (
                  <GuidePicker
                    heading="Choose a first step"
                    options={[
                      {
                        label: "Team server",
                        title: "Invite a reviewer",
                        detail:
                          "Try a pull request in Playground with test data. Before inviting teammates, set up HTTPS, sign-in and repository access.",
                        href: "/docs/server/deployment",
                        action: "Plan a deployment",
                      },
                      {
                        label: "Direct storage",
                        title: "Connect a bucket",
                        detail:
                          "Use Crab CLI with an existing bucket and an unused prefix. Preview the configuration before creating the repository.",
                        href: "/docs/cli/getting-started/first-repository",
                        action: "Configure a remote",
                      },
                    ]}
                  />
                )}
              </section>
            )}
            <p className="mt-10 border-t pt-5 text-sm text-muted-foreground">
              For {post.audience}
            </p>
            <ul
              className="mt-2 flex flex-wrap gap-x-4 gap-y-1 font-mono text-xs text-primary"
              aria-label="Topics"
            >
              {post.tags.map((tag) => (
                <li key={tag}>#{tag}</li>
              ))}
            </ul>
          </div>
        </div>
      </article>
      {related.length > 0 && (
        <section className="site-width pb-16" aria-label="More from the blog">
          <div className="grid gap-10 border-t pt-10 sm:grid-cols-2">
            {related.map((item) => (
              <PostPreview key={item.slug} post={item} />
            ))}
          </div>
        </section>
      )}
    </MarketingLayout>
  )
}
