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
    <div className="hidden items-center gap-2 lg:flex xl:gap-3">
      <NavigationMenu closeDelay={150} aria-label="Products">
        <NavigationMenuList>
          <NavigationMenuItem value="products">
            <NavigationMenuTrigger className="px-2 font-medium text-foreground hover:bg-muted hover:text-primary">
              Products
            </NavigationMenuTrigger>
            <MegaMenuProducts />
          </NavigationMenuItem>
        </NavigationMenuList>
      </NavigationMenu>
      <nav
        aria-label="Main"
        className="flex items-center gap-0.5 xl:gap-1"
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
            className="site-nav-link text-sm"
          >
            {name}
          </Link>
        ))}
      </nav>
    </div>
  )
}
