import {
  createContext,
  useCallback,
  useContext,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
} from "react";

// Account ownership survives a new sign-in; transport authority does not.
export const RequestIdentity = createContext<string | null>(null);
export const RequestSession = createContext<RequestSessionOwner | null>(null);
export interface RequestSessionOwner {
  key: string;
  current: () => boolean;
}
export class StaleRequest extends Error {
  constructor() {
    super("The request belongs to an earlier view or sign-in.");
  }
}
export function isStaleRequest(error: unknown) {
  return error instanceof StaleRequest;
}

export function captureRequest(current: () => boolean) {
  const check = () => {
    if (!current()) throw new StaleRequest();
  };
  return {
    current,
    check,
    async read<T>(read: () => Promise<T>): Promise<T> {
      check();
      try {
        return await read();
      } finally {
        check();
      }
    },
    async fetch(url: string, init?: RequestInit): Promise<Response> {
      check();
      let response: Response;
      try {
        response = await fetch(url, init);
      } catch (error) {
        check();
        throw error;
      }
      check();
      if (response.status === 401)
        window.dispatchEvent(new Event("crab-session-expired"));
      return response;
    },
  };
}
export type RequestLifetime = ReturnType<typeof captureRequest>;

export function useRequestSession(
  account: string | null,
  signIn: string | null,
): RequestSessionOwner {
  const identity = JSON.stringify([account, signIn]);
  const latest = useRef({ identity, epoch: 0 });
  if (latest.current.identity !== identity)
    latest.current = { identity, epoch: latest.current.epoch + 1 };
  const captured = latest.current;
  const key = JSON.stringify([identity, captured.epoch]);
  const mounted = useRef(true);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  return useMemo(
    () => ({
      key,
      current: () => mounted.current && latest.current === captured,
    }),
    [key, captured],
  );
}

export function useRequestLifetime(
  options: {
    scope?: string;
    route?: boolean;
    session?: RequestSessionOwner | null;
    reset?: () => void;
  } = {},
) {
  const account = useContext(RequestIdentity);
  const inherited = useContext(RequestSession);
  const session = options.session === undefined ? inherited : options.session;
  const route = options.route ? window.location.href : undefined;
  const key = JSON.stringify([account, session?.key, options.scope, route]);
  // Returning to a previous target must not revive its earlier in-flight work.
  const latest = useRef({ key });
  if (latest.current.key !== key) latest.current = { key };
  const owner = latest.current;
  const mounted = useRef(true);
  const previous = useRef(owner);
  const reset = useEffectEvent(() => options.reset?.());
  useLayoutEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  useLayoutEffect(() => {
    if (previous.current !== owner) {
      previous.current = owner;
      reset();
    }
  }, [owner]);
  return useCallback(
    (extra: () => boolean = () => true) => {
      return captureRequest(
        () =>
          mounted.current &&
          latest.current === owner &&
          (!session || session.current()) &&
          (route === undefined || window.location.href === route) &&
          extra(),
      );
    },
    [owner, session, route],
  );
}
