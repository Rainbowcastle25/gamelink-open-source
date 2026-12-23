import { useSyncExternalStore } from "react";

export function onVisibilityChange(listener: () => void): () => void {
  document.addEventListener("visibilitychange", listener);
  return () => document.removeEventListener("visibilitychange", listener);
}

export const isVisible = () => !document.hidden;

/** False while the window is minimized, so that polling can rest beside a game. */
export function useVisible(): boolean {
  return useSyncExternalStore(onVisibilityChange, isVisible);
}
