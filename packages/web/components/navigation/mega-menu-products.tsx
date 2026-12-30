import Link from "next/link"
import {
  Boxes,
  Database,
  Table2,
  Package,
  Plug,
  Rocket,
  Server,
  Terminal,
  HardDrive,
  ShieldCheck,
} from "lucide-react"
import type { LucideIcon } from "lucide-react"

import {
  NavigationMenuContent,
  NavigationMenuLink,
} from "@/components/ui/navigation-menu"

export interface MegaMenuGroupProps {
  items: Array<{
    icon: LucideIcon
    name: string
    description: string
    href: string
  }>
}

export function MegaMenuGroup({ items }: MegaMenuGroupProps) {
  return (
    <ul className="grid max-h-[calc(100svh-7rem)] w-[400px] gap-1 overflow-y-auto md:w-[500px] md:grid-cols-2 lg:w-[600px]">
      {items.map((item) => (
        <li key={item.href}>
          <NavigationMenuLink
            render={<Link href={item.href} prefetch={false} />}
            className="flex items-start gap-3 rounded-md p-3 text-sm transition-colors hover:bg-muted focus:bg-muted"
          >
            <div className="rounded-md bg-muted p-2">
              <item.icon className="size-4 text-foreground" />
            </div>
            <div className="space-y-1">
              <p className="text-sm leading-none font-medium">{item.name}</p>
              <p className="line-clamp-2 text-sm text-muted-foreground">
                {item.description}
              </p>
            </div>
          </NavigationMenuLink>
        </li>
      ))}
    </ul>
  )
}

export const siteLinks = [
  { name: "Docs", href: "/docs" },
  { name: "Library", href: "/library" },
  { name: "Use cases", href: "/use-cases" },
  { name: "Blog", href: "/blog" },
  { name: "Pricing", href: "/pricing" },
  { name: "Changelog", href: "/changelog" },
]

export const productNavItems: MegaMenuGroupProps["items"] = [
  {
    icon: Server,
    name: "Crab Server",
    description: "Git hosting for teams on your object storage",
    href: "/server",
  },
  {
    icon: Rocket,
    name: "Crab Playground",
    description: "Try Crab Server locally with one Docker command",
    href: "/docs/server/quickstart",
  },
  {
    icon: Terminal,
    name: "Crab CLI",
    description: "Serverless Git with direct bucket access",
    href: "/cli",
  },
  {
    icon: Boxes,
    name: "Models",
    description: "Track weights with code and configs",
    href: "/models",
  },
  {
    icon: Database,
    name: "Datasets",
    description: "Query Parquet at a commit",
    href: "/datasets",
  },
  {
    icon: Table2,
    name: "Tables",
    description: "Compare Iceberg snapshots",
    href: "/tables",
  },
  {
    icon: Package,
    name: "Packages",
    description: "Publish to a team registry",
    href: "/packages",
  },
  {
    icon: ShieldCheck,
    name: "Crab Auth Service",
    description: "Connect team identities to storage",
    href: "/auth",
  },
  {
    icon: HardDrive,
    name: "Crab Cache Service",
    description: "Reuse downloads across workstations",
    href: "/cache",
  },
  {
    icon: Plug,
    name: "Integrations",
    description: "Connect Git clients, storage and CI",
    href: "/integrations",
  },
]

export function MegaMenuProducts() {
  return (
    <NavigationMenuContent>
      <MegaMenuGroup items={productNavItems} />
    </NavigationMenuContent>
  )
}
