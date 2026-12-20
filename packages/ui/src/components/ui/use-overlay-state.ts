import {
  createContext,
  useContext,
  useEffect,
  useEffectEvent,
  useState,
} from "react";

export const OverlayVisibility = createContext(true);

export function preserveOutsideFocus(
  onCloseAutoFocus?: (event: Event) => void,
) {
  return (event: Event) => {
    onCloseAutoFocus?.(event);
    const scope = event.target;
    if (!(scope instanceof HTMLElement)) return;
    // Radix defers focus restoration until after unmount. Keep focus if the
    // user has already moved to another control while the overlay closed.
    const active = scope.ownerDocument.activeElement;
    if (
      active &&
      active !== scope.ownerDocument.body &&
      active.isConnected &&
      !scope.contains(active)
    )
      event.preventDefault();
  };
}

type Options = {
  open?: boolean;
  defaultOpen?: boolean;
  onOpenChange?: (open: boolean) => void;
};

export function useOverlayState({
  open,
  defaultOpen = false,
  onOpenChange,
}: Options) {
  const visible = useContext(OverlayVisibility);
  const [current, setCurrent] = useState(defaultOpen);
  function change(next: boolean) {
    if (open === undefined) setCurrent(next);
    onOpenChange?.(next);
  }
  const dismiss = useEffectEvent(() => change(false));
  useEffect(() => {
    if (!visible) dismiss();
  }, [visible]);
  return { open: visible && (open ?? current), onOpenChange: change };
}
