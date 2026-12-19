// The same route contract drives Desktop shortcuts and the bundled React screens.
export const serverPages = {
  device: ["Authorize Git", "/-/login/device"],
  home: ["Home", "/"],
  repositories: ["Repositories", "/-/repositories"],
  create: ["New repository", "/-/repositories/new"],
  import: ["Import repository", "/-/repositories/import"],
  organizations: ["Organizations", "/-/organizations"],
  datasets: ["Dataset catalog", "/-/datasets"],
  work: ["My work", "/-/work"],
  notifications: ["Notifications", "/-/notifications"],
  search: ["Code search", "/-/code-search"],
  account: ["Account settings", "/-/settings"],
  tokens: ["Access tokens", "/-/settings/tokens"],
  keys: ["S3 keys", "/-/settings/s3-keys"],
} as const;

export const repositoryPages = {
  code: ["Code", ""],
  issues: ["Issues", "/issues"],
  pulls: ["Pull requests", "/pulls"],
  projects: ["Projects", "/projects"],
  releases: ["Releases", "/releases"],
  data: ["Datasets", "/datasets"],
  tables: ["Tables", "/tables"],
  activity: ["Activity", "/settings/activity"],
  administration: ["Administration", "/settings"],
} as const;

export interface ServerTarget {
  origin: string;
  repository?: string;
  page: keyof typeof serverPages | keyof typeof repositoryPages;
}

export function serverOrigin(input: string): string {
  const value = input.trim();
  const address = value.includes("://") ? value : "https://" + value;
  const url = new URL(address);
  const local = ["localhost", "127.0.0.1", "[::1]"].includes(url.hostname);
  if (!(url.protocol === "https:" || (local && url.protocol === "http:")) ||
      url.username || url.password || url.port === "0" || url.pathname !== "/" || url.search || url.hash ||
      !/^https?:\/\/[^/?#\\@\s]+\/?$/i.test(address)) {
    throw new Error("Enter an HTTPS server address. HTTP is available on loopback only.");
  }
  return url.origin;
}

export function validRepository(value: string): boolean {
  const parts = value.split("/");
  return parts.length === 2 && parts.every(s => /^[a-zA-Z0-9_.-]{1,100}$/.test(s) && s !== "." && s !== "..");
}

export function serverURL({ origin, repository, page }: ServerTarget): string {
  const base = serverOrigin(origin);
  if (Object.hasOwn(serverPages, page)) return base + serverPages[page as keyof typeof serverPages][1];
  if (Object.hasOwn(repositoryPages, page) && repository && validRepository(repository)) {
    return base + "/" + repository + repositoryPages[page as keyof typeof repositoryPages][1];
  }
  throw new Error("Select a repository on this server.");
}

export function serverRemote(value: string) {
  try {
    const url = new URL(value);
    if (!/^https?:\/\/[^/?#\\@\s]+\/(?:git\/)?[\w.-]+\/[\w.-]+$/i.test(value)) return;
    const repository = url.pathname.replace(/^\/(?:git\/(?=[^/]+\/))?/, "").replace(/\.git$/, "");
    if (validRepository(repository)) return { origin: serverOrigin(url.origin), repository };
  } catch { return; }
}

export type ServerCommand =
  | { action: "login" | "status" | "logout"; origin: string }
  | { action: "list"; origin: string; owner: string; after?: string };

export interface ServerAccount { host: string; login: string; scopes: string[] }
export interface ServerCatalog {
  items: { nameWithOwner: string; visibility: string; isArchived: boolean }[];
  next: string | null;
}
