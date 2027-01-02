"use client"

import Link from "next/link"
import { usePathname } from "next/navigation"

const products = [
  { label: "Overview", href: "/docs" },
  { label: "Server", href: "/docs/server", section: "server" },
  { label: "CLI", href: "/docs/cli/getting-started", section: "cli" },
  { label: "Rust SDK", href: "/docs/sdk/getting-started", section: "sdk" },
]

export function DocsNav() {
  const section = usePathname().split("/")[2]
  return (
    <nav
      aria-label="Products"
      className="order-last flex h-11 w-full items-center justify-between text-sm md:order-none md:h-full md:w-auto md:gap-1"
    >
      {products.map(({ label, href, section: product }) => (
        <Link
          key={href}
          href={href}
          prefetch={false}
          aria-current={section === product ? "location" : undefined}
          className="site-nav-link"
        >
          {label}
        </Link>
      ))}
    </nav>
  )
}
