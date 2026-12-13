/** External services whose check runs belong to a repository CI connection. */
export type IntegrationProvider =
  | "github_actions"
  | "buildkite"
  | "gitlab"
  | "azure_pipelines"
  | "vercel"
  | "netlify"
  | "cloudflare_pages"
  | "render"
  | "sonarqube"
  | "circleci"
  | "bitrise"
  | "codecov"
  | "github_checks"
  | "gitlab_status"
  | "clippy"
  | "reviewdog"
  | "coderabbit"
  | "external";

const names: Record<IntegrationProvider, string> = {
  github_actions: "GitHub Actions",
  buildkite: "Buildkite",
  gitlab: "GitLab CI/CD",
  azure_pipelines: "Azure Pipelines",
  external: "External CI",
  vercel: "Vercel",
  netlify: "Netlify",
  cloudflare_pages: "Cloudflare Pages",
  render: "Render",
  sonarqube: "SonarQube Cloud & Server",
  circleci: "CircleCI",
  bitrise: "Bitrise",
  codecov: "Codecov",
  github_checks: "GitHub Checks",
  gitlab_status: "GitLab commit status",
  clippy: "Clippy",
  reviewdog: "reviewdog",
  coderabbit: "CodeRabbit",
};

export function providerName(provider: IntegrationProvider) {
  return names[provider];
}

export function isIntegrationProvider(
  value: unknown,
): value is IntegrationProvider {
  return typeof value === "string" && Object.hasOwn(names, value);
}

export function isDeployment(provider: IntegrationProvider) {
  return ["vercel", "netlify", "cloudflare_pages", "render"].includes(provider);
}

export function isWorkflowResult(provider: IntegrationProvider) {
  return provider === "circleci" || provider === "bitrise";
}

export function readsResults(provider: IntegrationProvider) {
  return (
    isDeployment(provider) ||
    isWorkflowResult(provider) ||
    provider === "sonarqube" ||
    provider === "codecov" ||
    provider === "github_checks" ||
    provider === "gitlab_status"
  );
}

export interface Policy {
  id: string;
  name: string;
  category: string;
  github_app?: string;
}
