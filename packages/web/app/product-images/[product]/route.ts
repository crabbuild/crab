import { productPages, type ProductSlug } from "@/lib/product-pages"
import { createProductImage } from "../product-image"

export const dynamic = "force-static"
export const dynamicParams = false

export function generateStaticParams() {
  return Object.keys(productPages).map((product) => ({ product }))
}

export async function GET(
  _request: Request,
  { params }: { params: Promise<{ product: string }> }
) {
  const { product } = await params
  if (!Object.hasOwn(productPages, product))
    return new Response(null, { status: 404 })
  return createProductImage(productPages[product as ProductSlug])
}
