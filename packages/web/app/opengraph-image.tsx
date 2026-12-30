import { SITE_TITLE } from "@/lib/metadata"
import { createSocialImage } from "./social-image"

export const alt = SITE_TITLE
export const size = { width: 1200, height: 630 }
export const contentType = "image/png"

export default function OpenGraphImage() {
  return createSocialImage()
}

export const dynamic = "force-static"
