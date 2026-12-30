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
      className="order-last flex h-11 w-full justify-between text-sm font-semibold md:order-none md:h-full md:w-auto md:gap-5 lg:gap-7"
    >
      {products.map(({ label, href, section: product }) => (
        <Link
          key={href}
          href={href}
          prefetch={false}
          aria-current={section === product ? "location" : undefined}
          className="flex items-center border-b-2 border-transparent text-muted-foreground hover:text-foreground aria-[current]:border-primary aria-[current]:text-primary"
        >
          {label}
        </Link>
      ))}
    </nav>
  )
}
