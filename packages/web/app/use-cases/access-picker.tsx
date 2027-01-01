"use client"

import { useState } from "react"
import Link from "next/link"
import { ArrowRight, ShieldCheck, Server, Cloud } from "lucide-react"
import { accessPlan } from "./examples"

const options = {
  server: {
    title: "Crab Server",
    icon: Server,
    href: "/docs/server/access/credentials",
    text: "Keep bucket access on the server. Give developers repository access over HTTPS and use a read-only deploy token for a checkout job.",
  },
  broker: {
    title: "Crab CLI + Crab Auth",
    icon: ShieldCheck,
    href: "/docs/cli/authentication/enterprise-auth",
    text: "Grant read access by group, operation and repository. A protected push stages the files so the service can verify changed paths before publication.",
  },
  provider: {
    title: "Crab CLI + cloud IAM",
    icon: Cloud,
    href: "/docs/cli/authentication/configuration",
    text: "Map the lab and the runner to separate roles for the project prefix. Test each role with a permitted read.",
  },
}

export function AccessPicker() {
  const [direct, setDirect] = useState(false)
  const [central, setCentral] = useState(true)
  const { title, icon: Icon, href, text } = options[accessPlan(direct, central)]
  return (
    <div className="grid gap-6 md:grid-cols-2 md:items-center md:gap-12">
      <fieldset className="divide-y border-y text-sm sm:text-base">
        <legend className="sr-only">Access requirements</legend>
        <label className="flex cursor-pointer items-start gap-3 py-5">
          <input
            type="checkbox"
            className="mt-1 size-4 shrink-0 accent-primary"
            checked={direct}
            onChange={(e) => setDirect(e.target.checked)}
          />
          <span>
            <strong>Clients must access the bucket directly.</strong>
            <span className="mt-1 block text-sm leading-6 text-muted-foreground">
              Leave off for a team Git endpoint.
            </span>
          </span>
        </label>
        <label className="flex items-start gap-3 py-5 has-enabled:cursor-pointer has-disabled:opacity-65">
          <input
            type="checkbox"
            className="mt-1 size-4 shrink-0 accent-primary"
            disabled={!direct}
            checked={direct && central}
            onChange={(e) => setCentral(e.target.checked)}
          />
          <span>
            <strong>Direct clients need central policy checks.</strong>
            <span className="mt-1 block text-sm leading-6 text-muted-foreground">
              {direct
                ? "Check repository operations against identity groups."
                : "Available for direct bucket access."}
            </span>
          </span>
        </label>
      </fieldset>
      <div className="rounded-2xl bg-primary-muted p-5 sm:p-8" role="status">
        <p className="section-kicker">Suggested setup</p>
        <p className="mt-4 flex items-center gap-3 text-xl font-bold sm:text-2xl">
          <Icon size={24} className="shrink-0 text-primary" />
          {title}
        </p>
        <figure className="mt-4 border-y border-primary/20 py-4 text-sm">
          <figcaption className="mb-2 text-xs font-semibold text-muted-foreground">
            File read path
          </figcaption>
          <div className="flex items-center gap-2 font-mono text-xs font-semibold sm:text-sm">
            {direct ? "Crab CLI" : "Git"}
            {!direct && (
              <>
                <ArrowRight size={15} className="shrink-0 text-primary" />
                Crab Server
              </>
            )}
            <span
              className="flex flex-1 items-center text-primary"
              aria-hidden="true"
            >
              <span className="h-px flex-1 bg-current" />
              <ArrowRight size={15} className="-ml-2 shrink-0" />
            </span>
            Bucket
          </div>
          {direct && (
            <p className="mt-2 text-xs text-muted-foreground">
              {central
                ? "Crab Auth issues temporary access before the read."
                : "The cloud provider checks the client’s identity."}
            </p>
          )}
        </figure>
        <p className="my-4 text-sm leading-6 sm:text-base sm:leading-7">
          {text}
        </p>
        <Link
          href={href}
          prefetch={false}
          className="inline-flex items-center gap-2 font-semibold text-primary hover:underline"
        >
          Read the setup guide <ArrowRight size={16} />
        </Link>
      </div>
    </div>
  )
}
