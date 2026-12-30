import { PathTrace } from "@/app/diagrams/path-trace"
import { traces } from "@/lib/traces"
import { HeroSection } from "@/components/marketing/hero-section"
import { MarketingLayout } from "@/components/marketing-layout"
import { CTASection } from "@/components/marketing/cta-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { createPageMetadata } from "@/lib/metadata"
import { GuidePicker } from "@/components/marketing/guide-picker"
import { WorkflowExample } from "@/components/marketing/workflow-example"

export const metadata = createPageMetadata({
  title: "Crab Auth Service",
  description:
    "Choose a credential for Git, automated jobs or direct object storage with Crab CLI.",
  path: "/auth",
})

export default function AuthPage() {
  return (
    <MarketingLayout>
      <HeroSection
        label="Crab Auth Service · Crab CLI"
        headline="Give each job the access it needs."
        subheadline="For direct storage, let developers sign in with their existing identity. Set repository and operation rules in Crab Auth and issue temporary credentials for the work."
        primaryCTA={{
          label: "Configure Crab Auth",
          href: "/docs/cli/authentication/self-hosted-auth-server",
        }}
        secondaryCTA={{ label: "Choose a credential", href: "#access" }}
        diagram={<PathTrace {...traces.auth} />}
      />
      <section
        id="access"
        className="site-width grid gap-8 py-14 lg:grid-cols-2 lg:gap-16 lg:py-20"
      >
        <div>
          <p className="section-kicker">Access guide</p>
          <h2 className="section-heading">Start with the remote.</h2>
          <p className="site-intro">
            Crab Server keeps bucket credentials on the server. With a direct
            Crab CLI remote, your machine talks to the bucket and needs storage
            access.
          </p>
        </div>
        <GuidePicker
          heading="What needs access?"
          options={[
            {
              label: "Git",
              title: "Clone from Crab Server",
              detail:
                "Create a repository token in the browser. Match credentials by path and use the token as the HTTPS password. Signing out invalidates the token.",
              href: "/docs/server/git",
              action: "Connect Git and Git LFS",
            },
            {
              label: "CI",
              title: "Run a read-only checkout",
              detail:
                "Ask a repository administrator for an expiring deploy token. Keep it in the CI secret store and limit access to the jobs that need this repository.",
              href: "/docs/server/git#read-only-ci",
              action: "Review deploy tokens",
            },
            {
              label: "Crab CLI",
              title: "Reach the bucket directly",
              detail:
                "Use your provider’s credentials or configure federated sign-in. For central policy, Crab Auth evaluates the identity, repository and requested operation.",
              href: "/docs/cli/authentication/enterprise-auth",
              action: "Compare storage providers",
            },
          ]}
        />
      </section>
      <div className="border-t bg-muted/30">
        <WorkflowExample
          heading="Check before a long run."
          setup="In a Crab CLI repository configured for federated sign-in, inspect the locally saved session before starting a transfer."
          title="Crab CLI · local session"
          code="crab storage auth status"
          check="Check the provider and token expiry. This reads local state. Test repository access separately with a permitted read."
          href="/docs/cli/authentication/auth-status"
          action="Read the status fields"
        />
      </div>
      <GuideChoices
        heading="Manage the session"
        choices={[
          {
            title: "Sign in",
            detail:
              "Follow the browser login from your terminal and verify the selected identity.",
            href: "/docs/cli/authentication/logging-in",
          },
          {
            title: "Set policy",
            detail:
              "Decide which teams can read a repository and which can publish changes.",
            href: "/docs/cli/authentication/authorization",
          },
          {
            title: "Sign out",
            detail:
              "Clear the local authentication state when switching accounts or leaving a machine.",
            href: "/docs/cli/authentication/logging-out",
          },
        ]}
      />
      <CTASection
        headline="Hosting Git for your team?"
        description="Configure sign-in and repository roles on Crab Server. Start with a test account and verify its permissions."
        primaryCTA={{
          label: "Team deployment",
          href: "/docs/server/deployment",
        }}
        secondaryCTA={{ label: "Explore Crab Server", href: "/server" }}
      />
    </MarketingLayout>
  )
}
