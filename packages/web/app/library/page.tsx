import Link from "next/link"
import { Suspense } from "react"
import {
  ArrowRight,
  BookOpen,
  Database,
  TableProperties,
  FileCheck2,
  Container,
} from "lucide-react"
import { LibraryJump } from "@/components/library/library-jump"
import { CheckHistory } from "@/components/library/check-history"
import {
  GuideList,
  LibraryIndexContent,
} from "@/components/library/library-index-content"
import { LibraryProgress } from "@/components/library/library-progress"
import { HeroSurface } from "@/components/marketing/hero-surface"
import { StructuredData } from "@/components/structured-data"
import { LIBRARY_PATHS } from "@/lib/library"
import { getLibraryGuides } from "@/lib/library-guides"
import { createPageMetadata, SITE_URL } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Crab Library • Hands-on Git, data and ML guides",
  description:
    "Practice pull request reviews, SQL analysis, Apache Iceberg migrations and Git LFS verification. Explore Crab Server and CLI guides with interactive examples.",
  path: "/library",
})

const labs = [
  {
    slug: "reproduce-dataset-sql",
    icon: Database,
    topic: "Data Studio",
    text: "Find the missing 25 sightings in a survey report.",
    color: "bg-teal-500/10 text-teal-700 dark:text-teal-300",
  },
  {
    slug: "iceberg-schema-review",
    icon: TableProperties,
    topic: "Apache Iceberg",
    text: "Spot a column that changed identity during a migration.",
    color: "bg-sky-500/10 text-sky-700 dark:text-sky-300",
  },
  {
    slug: "verify-lfs-download",
    icon: FileCheck2,
    topic: "Git LFS",
    text: "Catch a different model hiding behind the same filename.",
    color: "bg-indigo-500/10 text-indigo-700 dark:text-indigo-300",
  },
  {
    slug: "registry-storage-quota",
    icon: Container,
    topic: "Packages",
    text: "See which container layers fit under the quota.",
    color: "bg-orange-500/10 text-orange-800 dark:text-orange-300",
  },
]

export default function LibraryIndexPage() {
  const posts = getLibraryGuides()
  return (
    <>
      <StructuredData
        data={{
          "@context": "https://schema.org",
          "@type": "CollectionPage",
          name: "Crab Library",
          url: SITE_URL + "/library",
          mainEntity: {
            "@type": "ItemList",
            itemListElement: posts.map((post, i) => ({
              "@type": "ListItem",
              position: i + 1,
              name: post.title,
              url: SITE_URL + "/library/" + post.slug,
            })),
          },
        }}
      />
      <HeroSurface variant="split">
        <section className="site-width grid items-center gap-9 pt-10 md:pb-12 lg:grid-cols-[1fr_0.96fr] lg:gap-16 lg:py-16">
          <div>
            <span className="release-label">
              <BookOpen size={14} />
              Crab Library · {posts.length} guides
            </span>
            <h1 className="site-title max-w-xl text-balance">
              Practice a pull request review.
            </h1>
            <p className="site-intro">
              The build passed, but the merge is blocked. Check which commit the
              build tested, then run it on the latest change.
            </p>
            <div className="site-actions">
              <Link
                prefetch={false}
                className="site-action"
                href="/library/required-checks"
              >
                Read the CI guide <ArrowRight size={16} />
              </Link>
              <LibraryJump target="all-guides" />
            </div>
          </div>
          <div className="w-full max-w-xl">
            <CheckHistory />
          </div>
        </section>
      </HeroSurface>
      <section className="site-width grid gap-x-12 gap-y-8 py-12 lg:grid-cols-[0.8fr_1.5fr] lg:items-center lg:py-16">
        <div>
          <p className="section-kicker">Crab Server</p>
          <h2 className="section-heading">Four more tasks to try.</h2>
          <p className="mt-4 max-w-md leading-7 text-muted-foreground">
            Experiment with sample data in your browser. Each guide shows how to
            check the result in your own repository.
          </p>
        </div>
        <div className="grid gap-x-7 gap-y-2 sm:grid-cols-2">
          {labs.map(({ slug, icon: Icon, topic, text, color }) => (
            <Link
              prefetch={false}
              key={slug}
              href={"/library/" + slug}
              className="group border-t pt-5 pb-4 hover:border-primary"
            >
              <span className="flex items-center gap-2 text-sm font-semibold">
                <span className={"rounded-lg p-2 " + color}>
                  <Icon size={18} />
                </span>
                {topic}
                <ArrowRight
                  size={16}
                  className="ml-auto text-primary transition-transform group-hover:translate-x-1"
                />
              </span>
              <span className="mt-3 block text-lg leading-snug font-semibold text-balance group-hover:text-primary">
                {text}
              </span>
            </Link>
          ))}
        </div>
      </section>
      <section id="all-guides" className="scroll-mt-16 border-t bg-muted/20">
        <div className="site-width pt-12 pb-20">
          <div className="mb-9 grid items-end gap-x-8 sm:grid-cols-[1fr_minmax(16rem,22rem)]">
            <div>
              <p className="section-kicker">
                {LIBRARY_PATHS.length} learning paths
              </p>
              <h2 className="section-heading">All guides</h2>
            </div>
            <LibraryProgress total={posts.length} />
          </div>
          <Suspense fallback={<GuideList posts={posts} />}>
            <LibraryIndexContent posts={posts} />
          </Suspense>
        </div>
      </section>
    </>
  )
}
