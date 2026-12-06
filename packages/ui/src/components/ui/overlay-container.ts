import { createContext } from "react";

// Portals inside a native modal must share its top layer and focus boundary.
export const OverlayContainer = createContext<HTMLElement | undefined>(
  undefined,
);
