/** External services whose check runs belong to a repository CI connection. */
export type IntegrationProvider =
  | "github_actions"
  | "buildkite"
  | "gitlab"
  | "azure_pipelines"
  | "coderabbit"
  | "external";

const names: Record<IntegrationProvider, string> = {
  github_actions: "GitHub Actions",
  buildkite: "Buildkite",
  gitlab: "GitLab CI/CD",
  azure_pipelines: "Azure Pipelines",
  external: "External CI",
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
