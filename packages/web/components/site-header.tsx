import {
  FullSearchTrigger,
  SearchTrigger,
} from "fumadocs-ui/layouts/shared/slots/search-trigger"
import { DocsNav } from "@/components/docs/docs-nav"
import { cn } from "@/lib/utils"
import { GitHubLink } from "./github-link"
import Link from "next/link"
import { SITE_URL } from "@/lib/metadata"
import { ThemeToggle } from "./theme-toggle"
import { CrabLogo } from "./crab-logo"
import { MegaMenu } from "@/components/navigation/mega-menu"
import { MobileNav } from "@/components/navigation/mobile-nav"

async function starCount(): Promise<number | null> {
  try {
    const response = await fetch(
      "https://api.github.com/repos/crabbuild/crab/stargazers/count",
      {
        headers: {
          Accept: "application/vnd.github+json",
          "X-GitHub-Api-Version": "2026-03-10",
        },
        cache: "force-cache",
      }
    )

    if (!response.ok) return null

    const repository: unknown = await response.json()
    if (
      typeof repository !== "object" ||
      repository === null ||
      !("count" in repository) ||
      typeof repository.count !== "number"
    ) {
      return null
    }

    return repository.count
  } catch {
    // The repository link must remain usable when GitHub is unavailable.
    return null
  }
}

export async function SiteHeader({ docs = false }: { docs?: boolean }) {
  const stars = docs ? null : await starCount()
  return (
    <header
      className={cn(
        "site-header sticky top-0 z-40 border-b bg-card",
        docs ? "h-(--fd-banner-height)" : "h-[4.4375rem]"
      )}
    >
      <div className="site-width flex h-full flex-wrap items-center gap-x-2 md:flex-nowrap">
        <div className="flex items-center gap-2 text-lg font-bold tracking-[-.04em] md:mr-5 lg:mr-8 lg:text-xl">
          <Link
            href={docs ? SITE_URL : "/"}
            aria-label="Crab home"
            prefetch={false}
            className="flex items-center gap-2"
          >
            <CrabLogo size={34} className="text-primary" /> Crab
          </Link>
          {docs && (
            <>
              <span
                aria-hidden="true"
                className="font-normal text-muted-foreground"
              >
                /
              </span>
              <Link href="/docs" prefetch={false}>
                Docs
              </Link>
            </>
          )}
        </div>
        {docs ? <DocsNav /> : <MegaMenu />}
        <div className="ml-auto flex h-13 items-center">
          <FullSearchTrigger
            className={cn(
              "mr-3 hidden h-9 rounded-lg border-border bg-muted px-3 hover:bg-accent md:inline-flex",
              docs ? "w-48 lg:mr-6 lg:w-68" : "w-48 xl:w-60"
            )}
          />
          <SearchTrigger className="size-11 md:hidden" />
          <ThemeToggle />
          <GitHubLink stars={stars} />
          {!docs && <MobileNav />}
        </div>
      </div>
    </header>
  )
}
