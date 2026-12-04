import { Disclosure } from "@/components/ui/collapsible";
import type { ReactNode } from "react";

export function RecoveryPanel({
  title,
  icon,
  description,
  children,
}: {
  title: string;
  icon: ReactNode;
  description: string;
  children: ReactNode;
}) {
  return (
    <div className="mx-auto w-full max-w-6xl px-4 pt-4 sm:px-8">
      <section
        aria-label={title}
        className="rounded-lg border bg-card text-sm text-card-foreground"
      >
        <header className="flex items-start gap-3 border-b bg-muted/40 px-4 py-3">
          <span className="mt-0.5 shrink-0 text-muted-foreground">{icon}</span>
          <div>
            <h2 className="font-semibold">{title}</h2>
            <p className="mt-0.5 max-w-prose text-muted-foreground">
              {description}
            </p>
          </div>
        </header>
        {children}
      </section>
    </div>
  );
}

export function RecoveryDetails({
  label,
  values,
}: {
  label: string;
  values: ReadonlyArray<readonly [string, string]>;
}) {
  return (
    <Disclosure
      summary={label}
      summaryClassName="min-h-8 font-medium text-muted-foreground hover:text-foreground"
    >
      <dl className="mt-1 grid gap-x-4 gap-y-2 text-xs sm:grid-cols-[max-content_minmax(0,1fr)]">
        {values.map(([name, value]) => (
          <div key={name} className="grid gap-0.5 sm:contents">
            <dt className="text-muted-foreground">{name}</dt>
            <dd className="font-mono wrap-anywhere">{value}</dd>
          </div>
        ))}
      </dl>
    </Disclosure>
  );
}
