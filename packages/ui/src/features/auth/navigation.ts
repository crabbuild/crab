export const signInPath = "/-/sign-in";

export function signInReturnTo(url: URL) {
  const value =
    url.pathname === signInPath
      ? (url.searchParams.get("return_to") ?? "/")
      : `${url.pathname}${url.search}${url.hash}`;
  if (
    !value.startsWith("/") ||
    value.startsWith("//") ||
    value.includes("\\") ||
    /[\u0000-\u001f\u007f]/.test(value)
  )
    return "/";
  const target = new URL(value, url.origin);
  if (
    target.origin !== url.origin ||
    target.pathname === signInPath ||
    target.pathname === "/auth" ||
    target.pathname.startsWith("/auth/")
  )
    return "/";
  target.searchParams.delete("auth_error");
  return `${target.pathname}${target.search}${target.hash}`;
}

export function signInHref(url: URL) {
  return `${signInPath}?${new URLSearchParams({ return_to: signInReturnTo(url) })}`;
}

export function connectionSignInHref(
  connection: string,
  url: URL,
  signUp = false,
) {
  const query = new URLSearchParams({ return_to: signInReturnTo(url) });
  if (signUp) query.set("sign_up", "true");
  return `/auth/connections/${encodeURIComponent(connection)}/login?${query}`;
}
