"use client"

import Link from "next/link"
import { usePathname } from "next/navigation"
import {
  NavigationMenu,
  NavigationMenuItem,
  NavigationMenuList,
  NavigationMenuTrigger,
} from "@/components/ui/navigation-menu"
import { MegaMenuProducts, siteLinks } from "./mega-menu-products"

export function MegaMenu() {
  const path = usePathname()
  return (
    <div className="hidden items-center gap-4 lg:flex xl:gap-6">
      <NavigationMenu closeDelay={150} aria-label="Products">
        <NavigationMenuList>
          <NavigationMenuItem value="products">
            <NavigationMenuTrigger className="px-0 font-semibold text-muted-foreground hover:bg-transparent hover:text-foreground">
              Products
            </NavigationMenuTrigger>
            <MegaMenuProducts />
          </NavigationMenuItem>
        </NavigationMenuList>
      </NavigationMenu>
      <nav
        aria-label="Main"
        className="flex h-17.5 items-stretch gap-4 xl:gap-6"
      >
        {siteLinks.map(({ href, name }) => (
          <Link
            key={href}
            href={href}
            prefetch={false}
            aria-current={
              path === href || path.startsWith(href + "/")
                ? "location"
                : undefined
            }
            className="flex items-center border-b-2 border-transparent text-sm font-semibold text-muted-foreground hover:text-foreground aria-[current]:border-primary aria-[current]:text-primary"
          >
            {name}
          </Link>
        ))}
      </nav>
    </div>
  )
}
