import { ProtectedPush } from "@/app/diagrams/protected-push"
import {
  ProductComparison,
  ProductDetails,
} from "@/components/marketing/product-comparison"
import { TechnicalSection } from "@/components/marketing/technical-section"
import { AuthPolicy } from "@/app/diagrams/auth-policy"
import { Fingerprint, GitBranch, KeyRound } from "lucide-react"
import { HeroSection } from "@/components/marketing/hero-section"
import { ProductNav } from "@/components/marketing/product-nav"
import {
  ProductPage,
  ProductQuestions,
  ProductStory,
  ProductHighlights,
} from "@/components/marketing/product-page"
import { CTASection } from "@/components/marketing/cta-section"
import { GuideChoices } from "@/components/marketing/guide-choices"
import { productMetadata } from "@/lib/product-pages"
import { GuidePicker } from "@/components/marketing/guide-picker"
import { WorkflowExample } from "@/components/marketing/workflow-example"

export const metadata = productMetadata("auth")

export default function AuthPage() {
  return (
    <ProductPage product="auth">
      <HeroSection
        label="Crab Auth Service · Crab CLI"
        headline="Set storage access by team and repository."
        subheadline="Connect your OIDC identity provider to Crab CLI. Crab Auth checks the group, repository and operation before issuing temporary access to object storage."
        primaryCTA={{
          label: "Configure Crab Auth",
          href: "/docs/cli/authentication/self-hosted-auth-server",
        }}
        secondaryCTA={{ label: "Choose a credential", href: "#access" }}
        diagram={<AuthPolicy />}
      />
      <ProductNav
        links={[
          ["access", "Credentials"],
          ["policy", "Policy"],
          ["receive", "Protected pushes"],
          ["rollout", "Rollout"],
        ]}
      />
      <ProductHighlights
        label="How Crab Auth works"
        features={[
          {
            icon: Fingerprint,
            title: "Use your existing identity",
            text: "Developers sign in through a browser or device code. The CLI presents the resulting identity to your self-hosted policy service.",
            href: "/docs/cli/authentication/logging-in",
          },
          {
            icon: KeyRound,
            title: "Scope each request",
            text: "Let an analyst fetch a dataset while a model author updates weights. Deny rules take precedence over grants for the same request.",
            href: "/docs/cli/authentication/authorization",
          },
          {
            icon: GitBranch,
            title: "Verify protected pushes",
            text: "The client uploads to a staging prefix. Before publishing, the service checks the actual changed paths against policy and verifies the bundle.",
            href: "/docs/cli/authentication/self-hosted-auth-server#request-flow",
          },
        ]}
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
      <ProductComparison
        id="authority"
        heading="Where should a direct remote check access?"
        columns={["Approach", "Who sets the rules", "When it fits"]}
        rows={[
          [
            "Cloud credentials",
            "Your storage provider checks the caller’s role and bucket policy.",
            "Workstations and CI already have the right cloud identities.",
          ],
          [
            "Direct federation",
            "The provider maps an identity token to a cloud role.",
            "You want short-lived access and can express each permission in provider policies.",
          ],
          [
            "Crab Auth",
            "Your service matches an identity or group to repository patterns and named operations.",
            "A team needs the same review process for access to multiple projects or protected pushes.",
          ],
        ]}
        href="/docs/cli/authentication/enterprise-auth"
        action="Compare federation options"
      />
      <div id="policy">
        <WorkflowExample
          heading="Let analysts reproduce a result."
          setup="Grant the analysts group enough access to clone the survey, fetch new commits and hydrate inputs. In this isolated policy there’s no permission to publish a model or push a dataset change."
          title="policy.yaml · AWS example"
          code={
            'version: "1"\ndefault_provider: aws\n\nrules:\n  - group: analysts\n    repos: ["datasets/survey"]\n    operations: [clone, fetch, hydrate]'
          }
          check="Match the group name to the identity provider’s claim. Review other grants for the same identity. Matching allows combine and a matching deny wins."
          href="/docs/cli/authentication/self-hosted-auth-server"
          action="Write a policy"
        />
      </div>
      <div className="border-y bg-muted/25">
        <ProductStory
          reverse
          id="receive"
          label="Protected receive · Example"
          heading="Check what the push actually changes."
          href="/docs/cli/authentication/self-hosted-auth-server#request-flow"
          action="Follow a staged push"
          example={<ProtectedPush />}
        >
          <p>
            A model author can update files under <code>models/*</code>. Their
            client requests permission and uploads a bundle to a staging prefix.
            The service reads that bundle to verify the changed paths.
          </p>
          <p>
            Try adding a training file or rewriting the branch. Either change
            stops this update. After checking the bundle, the service publishes
            only if the branch still points to the expected commit.
          </p>
        </ProductStory>
      </div>
      <TechnicalSection
        heading="Use your team’s identity provider."
        description="Register a public OAuth client with browser and device-code flows. Include email and groups in the ID token. Point Crab CLI at the issuer, client ID and your service’s credentials endpoint, then run crab storage auth login."
        href="/docs/cli/authentication/logging-in"
        action="Sign in from a terminal"
      />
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
      <ProductStory
        id="rollout"
        label="Rollout checklist"
        heading="Test the boundary with two accounts."
        href="/docs/cli/authentication/self-hosted-auth-server#start-the-authentication-server"
        action="Run the local policy tests"
        example={
          <ProductDetails
            items={[
              [
                "Analyst",
                "Clone the survey and hydrate one file. Attempt a push and verify that the remote branch stays put.",
              ],
              [
                "Model author",
                "Submit a permitted model update, then add a path outside the grant and check that the second update fails.",
              ],
              [
                "Operator",
                "Compare the visible refs and changed files with the expected results. Check issuance logs for the identity and repository.",
              ],
            ]}
          />
        }
      >
        <p>
          Use a disposable repository and accounts with different grants. A
          successful login proves the identity. A permitted read and a rejected
          write show what that identity can do.
        </p>
      </ProductStory>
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
      <ProductQuestions
        heading="Choose where to enforce access."
        href="/docs/cli/authentication/authorization"
        action="Compare authorization options"
        questions={[
          [
            "When is provider IAM enough?",
            "If your cloud roles already express every access rule you need, use provider credentials or direct federation. Add Crab Auth when repository patterns, group grants or operation-specific policies need a central place to live.",
          ],
          [
            "Can a developer overwrite a protected branch?",
            "Protected receive accepts branch updates and rejects non-fast-forward changes. A push grant lets a developer submit an update for verification. The service checks the actual staged changes again before publication.",
          ],
          [
            "Does changing the authentication service move any files?",
            "The repository stays in the same bucket. Changing the authentication endpoint changes which service evaluates the request. Verify that service’s provider configuration and run a permitted read before rolling it out.",
          ],
          [
            "Is this the sign-in service for Crab Server?",
            "Crab Auth serves direct Crab CLI remotes. Configure team sign-in, organization roles and repository permissions on Crab Server when developers connect to the server over HTTPS.",
          ],
        ]}
      />
      <CTASection
        headline="Start with one repository policy."
        description="Connect your identity provider and verify read and write access on a test remote."
        primaryCTA={{
          label: "Set up Crab Auth",
          href: "/docs/cli/authentication/self-hosted-auth-server",
        }}
        secondaryCTA={{ label: "Explore Crab Server", href: "/server" }}
      />
    </ProductPage>
  )
}
