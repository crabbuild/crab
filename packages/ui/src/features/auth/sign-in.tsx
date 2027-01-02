import { ArrowRightIcon, CircleAlertIcon, GlobeIcon } from "lucide-react";
import { MarkGithubIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import type { Session } from "@/lib/contracts";
import crabMark from "../../../../web/crab.optimized.svg";
import "./sign-in.css";

export function SignIn({
  mode,
  canSignUp,
  url,
}: {
  mode: Session["mode"];
  canSignUp: boolean;
  url: URL;
}) {
  const github = mode === "github";
  const failed = url.searchParams.has("auth_error");
  const login = signInHref(url);

  return (
    <section className="sign-in" aria-labelledby="sign-in-title">
      <div className="sign-in-logo flex items-center gap-2 font-semibold">
        <img className="brand-mark" src={crabMark} alt="" />
        Crab Server
      </div>
      <h1 id="sign-in-title">Sign in to Crab</h1>
      {failed && (
        <p className="sign-in-error" role="alert">
          <CircleAlertIcon aria-hidden="true" />
          <span>
            We couldn’t sign you in. Try again or contact your administrator.
          </span>
        </p>
      )}
      <Button asChild className="sign-in-action">
        <a href={login}>
          {github && <MarkGithubIcon aria-hidden="true" />}
          {github ? "Continue with GitHub" : "Continue to sign in"}
          {!github && <ArrowRightIcon aria-hidden="true" />}
        </a>
      </Button>
      <p className="sign-in-help">
        {github || canSignUp ? (
          <>
            New to Crab?{" "}
            <a
              href={
                github ? "https://github.com/signup" : `${login}&sign_up=true`
              }
            >
              {github ? "Sign up with GitHub" : "Sign up"}
            </a>
          </>
        ) : (
          <>
            If your provider offers registration, choose{" "}
            <strong>Sign up</strong> on the next page.
          </>
        )}
      </p>
      <Link className="sign-in-public" href="/-/public">
        <GlobeIcon aria-hidden="true" size={16} />
        Browse public repositories
      </Link>
    </section>
  );
}

export function signInHref(url: URL) {
  const query = new URLSearchParams(url.search);
  query.delete("auth_error");
  const search = query.toString();
  const returnTo = `${url.pathname}${search ? `?${search}` : ""}${url.hash}`;
  return `/auth/login?${new URLSearchParams({ return_to: returnTo })}`;
}
