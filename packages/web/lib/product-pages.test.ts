import { describe, expect, it } from "vitest"
import { productNavItems } from "@/components/navigation/mega-menu-products"
import {
  productMetadata,
  productPages,
  type ProductSlug,
} from "./product-pages"

const slugs = Object.keys(productPages) as ProductSlug[]

describe("Product search and sharing", () => {
  it("covers every product in the navigation", () => {
    expect(productNavItems.map(({ href }) => href).sort()).toEqual(
      slugs.map((slug) => `/${slug}`).sort()
    )
  })

  it.each(["title", "description"] as const)(
    "uses a distinct %s for each page",
    (field) => {
      expect(new Set(slugs.map((slug) => productPages[slug][field])).size).toBe(
        slugs.length
      )
    }
  )

  it.each(slugs)(
    "shares the canonical %s page with its own preview",
    (slug) => {
      const images = [
        expect.objectContaining({ url: `/product-images/${slug}` }),
      ]
      expect(productMetadata(slug)).toMatchObject({
        alternates: { canonical: `/${slug}` },
        openGraph: { url: `/${slug}`, images },
        twitter: { images },
      })
    }
  )
})
