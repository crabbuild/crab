import type { MetadataRoute } from "next"

import { CRAB_LOGO_PATH, SITE_DESCRIPTION, SITE_NAME, SITE_TITLE } from "@/lib/metadata"

export default function manifest(): MetadataRoute.Manifest {
  return {
    name: SITE_TITLE,
    short_name: SITE_NAME,
    description: SITE_DESCRIPTION,
    start_url: "/",
    display: "standalone",
    background_color: "#ffffff",
    theme_color: "#10263a",
    icons: [
      {
        src: CRAB_LOGO_PATH,
        sizes: "any",
        type: "image/svg+xml",
      },
      {
        src: "/apple-icon.png",
        sizes: "180x180",
        type: "image/png",
      },
    ],
  }
}

export const dynamic = "force-static"
