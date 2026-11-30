import { useId, useState } from "react";
import { CircleAlertIcon, LogInIcon, UserRoundPlusIcon } from "lucide-react";
import { MarkGithubIcon } from "@primer/octicons-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Card, CardContent, CardHeader } from "@/components/ui/card";
import type { AuthChoice, AuthChoices, Session } from "@/lib/contracts";
import { useRequest } from "@/lib/api";
import { connectionSignInHref } from "./navigation";
import crabMark from "../../../../web/crab.optimized.svg";
import "./sign-in.css";

export function SignIn({ mode, url }: { mode: Session["mode"]; url: URL }) {
  const prefix = useId();
  const [after, setAfter] = useState<string | null>(null);
  const [previous, setPrevious] = useState<AuthChoice[]>([]);
  const choices = useRequest<AuthChoices>(
    mode === "local"
      ? null
      : `/auth/connections${after ? `?${new URLSearchParams({ after })}` : ""}`,
  );
  const failed = url.searchParams.has("auth_error");
  const unavailable =
    url.searchParams.get("auth_error") === "connection_unavailable";
  const reload = () => {
    setPrevious([]);
    setAfter(null);
    choices.retry();
  };

  return (
    <section className="sign-in" aria-labelledby="sign-in-title">
      <div className="sign-in-logo" aria-hidden="true">
        <img className="brand-mark" src={crabMark} alt="" />
      </div>
      <Card className="sign-in-content">
        <CardHeader className="sign-in-header">
          <h1 id="sign-in-title">Sign in to Crab</h1>
        </CardHeader>
        <CardContent>
          {failed ? (
            <p className="sign-in-error" role="alert">
              <CircleAlertIcon aria-hidden="true" />
              <span>
                {unavailable
                  ? "This sign-in connection is no longer available. Choose another connection or reload the options."
                  : "We couldn’t sign you in. Try again or contact your administrator."}
              </span>
            </p>
          ) : null}
          {mode === "local" ? (
            <p>
              This server uses local access and does not require provider
              sign-in.
            </p>
          ) : (
            <Result state={choices} timingLabel="Sign-in options">
              {(page) => {
                const items = [...previous, ...page.items];
                return (
                  <div className="sign-in-actions">
                    {items.map((choice) => {
                      const github = choice.protocol === "github";
                      const label = `${prefix}-${choice.id}`;
                      const login = connectionSignInHref(choice.id, url);
                      return (
                        <div
                          key={choice.id}
                          className="sign-in-actions"
                          role="group"
                          aria-labelledby={label}
                        >
                          <h2
                            id={label}
                            className="m-0 break-words text-sm font-medium"
                          >
                            {choice.name}
                          </h2>
                          <Button asChild className="sign-in-action">
                            <a href={login}>
                              {github ? (
                                <MarkGithubIcon aria-hidden="true" />
                              ) : (
                                <LogInIcon aria-hidden="true" />
                              )}
                              <span className="min-w-0 truncate">
                                Continue with {choice.name}
                              </span>
                            </a>
                          </Button>
                          {github || choice.can_sign_up ? (
                            <Button
                              asChild
                              variant="outline"
                              className="sign-in-action"
                            >
                              <a
                                href={
                                  github
                                    ? "https://github.com/signup"
                                    : connectionSignInHref(choice.id, url, true)
                                }
                              >
                                <UserRoundPlusIcon aria-hidden="true" />
                                <span className="min-w-0 truncate">
                                  {github
                                    ? "Sign up with GitHub"
                                    : `Sign up with ${choice.name}`}
                                </span>
                              </a>
                            </Button>
                          ) : (
                            <p className="m-0 text-sm text-muted-foreground">
                              If your provider offers registration, you can sign
                              up on its sign-in page.
                            </p>
                          )}
                        </div>
                      );
                    })}
                    {page.next ? (
                      <Button
                        type="button"
                        variant="outline"
                        onClick={() => {
                          setPrevious(items);
                          setAfter(page.next);
                        }}
                      >
                        Load more sign-in options
                      </Button>
                    ) : items.length === 0 ? (
                      <>
                        <p role="status">
                          No sign-in connections are available. Contact your
                          administrator or try again.
                        </p>
                        <Button
                          type="button"
                          variant="outline"
                          onClick={reload}
                        >
                          Reload sign-in options
                        </Button>
                      </>
                    ) : null}
                  </div>
                );
              }}
            </Result>
          )}
          <Button asChild variant="ghost" className="sign-in-action mt-3">
            <Link href="/-/public">Browse public repositories</Link>
          </Button>
        </CardContent>
      </Card>
    </section>
  );
}
