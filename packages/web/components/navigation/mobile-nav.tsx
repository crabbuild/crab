"use client"

import { useRef } from "react"
import Link from "next/link"
import { Menu, X } from "lucide-react"
import { productNavItems, siteLinks } from "./mega-menu-products"

export function MobileNav() {
  const dialog = useRef<HTMLDialogElement>(null)
  function closeMenu() {
    dialog.current?.close()
  }

  return (
    <div className="lg:hidden">
      <button
        type="button"
        onClick={() => dialog.current?.showModal()}
        aria-label="Open navigation menu"
        className="flex size-9 items-center justify-center rounded-md hover:bg-muted"
      >
        <Menu size={20} />
      </button>
      <dialog
        ref={dialog}
        aria-label="Site menu"
        className="ml-auto h-dvh max-h-none w-full max-w-sm overflow-y-auto overscroll-contain bg-background p-5 text-foreground backdrop:bg-foreground/25"
      >
        <div className="flex items-center justify-between pb-4">
          <span className="font-bold">Products</span>
          <button
            type="button"
            className="rounded-md p-2 hover:bg-muted"
            onClick={closeMenu}
            aria-label="Close navigation menu"
          >
            <X size={20} />
          </button>
        </div>
        <nav aria-label="Products">
          {productNavItems.map(({ href, name, icon: Icon }) => (
            <Link
              key={href}
              href={href}
              prefetch={false}
              onClick={closeMenu}
              className="flex min-h-12 items-center gap-3 border-t text-sm font-medium hover:text-primary"
            >
              <Icon size={17} className="text-primary" />
              {name}
            </Link>
          ))}
        </nav>
        <nav aria-label="Main" className="mt-3 grid grid-cols-2 border-t pt-4">
          {siteLinks.map(({ href, name }) => (
            <Link
              key={href}
              href={href}
              prefetch={false}
              onClick={closeMenu}
              className="py-3 font-semibold hover:text-primary"
            >
              {name}
            </Link>
          ))}
        </nav>
      </dialog>
    </div>
  )
}
