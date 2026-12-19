export function serverOrigin(input: string): string {
  const value = input.trim();
  const address = value.includes("://") ? value : "https://" + value;
  const url = new URL(address);
  if (url.protocol !== "https:" ||
      url.username || url.password || url.port === "0" || url.pathname !== "/" || url.search || url.hash ||
      !/^https:\/\/[^/?#\\@\s]+\/?$/i.test(address)) {
    throw new Error("Enter an HTTPS server address.");
  }
  return url.origin;
}

export function validRepository(value: string): boolean {
  const parts = value.split("/");
  return parts.length === 2 && parts.every(s => /^[a-zA-Z0-9_.-]{1,100}$/.test(s) && s !== "." && s !== "..");
}

export function serverRemote(value: string) {
  try {
    const url = new URL(value);
    if (!/^https:\/\/[^/?#\\@\s]+\/(?:git\/)?[\w.-]+\/[\w.-]+$/i.test(value)) return;
    const repository = url.pathname.replace(/^\/(?:git\/(?=[^/]+\/))?/, "").replace(/\.git$/, "");
    if (validRepository(repository)) return { origin: serverOrigin(url.origin), repository };
  } catch { return; }
}

export interface ServerCommand { action: "login" | "status" | "logout"; origin: string }
export interface ServerAccount { host: string; login: string; scopes: string[] }
