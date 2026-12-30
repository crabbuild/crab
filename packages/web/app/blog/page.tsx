import { CoastalHero } from "@/components/marketing/coastal-hero"
import Link from "next/link"
import { ArrowRight } from "lucide-react"

import { PathTrace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs"
import { CurrentSubjectDiagram } from "@/components/marketing/current-subject-diagram"
import { MarketingLayout } from "@/components/marketing-layout"
import { PostPreview } from "@/components/blog/post-preview"
import { getBlogPosts } from "@/lib/blog-posts"
import { createPageMetadata } from "@/lib/metadata"

export const metadata = createPageMetadata({
  title: "Crab Blog",
  description:
    "Notes from the Crab team on Git, large files and the storage behind your repositories.",
  path: "/blog",
})

export default function BlogPage() {
  const [latest, ...archive] = getBlogPosts()
  return (
    <MarketingLayout>
      <CoastalHero>
        <div className="site-width">
          <header className="flex flex-wrap items-end justify-between gap-6 border-b pt-8 pb-7 lg:pt-12">
            <div>
              <p className="section-kicker">Engineering &amp; field notes</p>
              <h1 className="site-title mt-2">Crab Blog</h1>
            </div>
            <div className="flex gap-6 pb-1 text-sm font-semibold">
              <Link className="hover:text-primary" href="/library">
                Learning library
              </Link>
              <Link
                className="flex items-center gap-2 hover:text-primary"
                href="/changelog"
              >
                Release notes <ArrowRight size={16} />
              </Link>
            </div>
          </header>
          {latest && (
            <section aria-label="Latest story" className="py-9 lg:py-12">
              <PostPreview featured post={latest} />
            </section>
          )}
        </div>
      </CoastalHero>
      <div className="site-width pb-16">
        <section
          aria-label="More stories"
          className="grid gap-10 border-t pt-10 sm:grid-cols-2"
        >
          {archive.map((post) => (
            <PostPreview key={post.slug} post={post} />
          ))}
        </section>
        <Tabs defaultValue="cli" className="mt-12 gap-7 border-t pt-10">
          <TabsList aria-label="Explore the architecture">
            <TabsTrigger value="cli">CLI file storage</TabsTrigger>
            <TabsTrigger value="server">Server reviews</TabsTrigger>
          </TabsList>
          <TabsContent
            value="cli"
            className="grid items-center gap-8 md:grid-cols-[1fr_minmax(0,26rem)] lg:gap-24"
          >
            <div>
              <p className="text-sm font-semibold text-primary">
                From the learning library
              </p>
              <h2 className="mt-3 text-3xl font-bold sm:text-4xl">
                How does Crab connect to Git?
              </h2>
              <p className="site-intro">
                Follow one model from your working tree to object storage. See
                what the Crab CLI filter puts in the commit and what the Git
                remote helper transfers.
              </p>
              <Link
                className="mt-5 inline-flex items-center gap-2 font-semibold hover:text-primary"
                href="/library/git-remote-helpers-filter-processes"
                prefetch={false}
              >
                Follow the file <ArrowRight size={16} />
              </Link>
            </div>
            <CurrentSubjectDiagram />
          </TabsContent>
          <TabsContent
            value="server"
            className="grid items-center gap-8 md:grid-cols-2 lg:gap-16"
          >
            <div>
              <p className="text-sm font-semibold text-primary">
                From the server guides
              </p>
              <h2 className="mt-3 text-3xl font-bold sm:text-4xl">
                Where does a review live?
              </h2>
              <p className="site-intro">
                Leave a comment on a model change. The conversation grows while
                the Git commit stays the same. See how Cellar connects the two.
              </p>
              <Link
                className="mt-5 inline-flex items-center gap-2 font-semibold hover:text-primary"
                href="/docs/server/architecture"
                prefetch={false}
              >
                Read the architecture guide <ArrowRight size={16} />
              </Link>
            </div>
            <PathTrace {...traces.architecture} />
          </TabsContent>
        </Tabs>
      </div>
    </MarketingLayout>
  )
}
