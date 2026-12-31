import { useEffect, useState } from "react";
import { useVisible } from "./useVisible";

/** Re-renders every `ms` so relative times ("2m ago") stay fresh. Rests while the window is hidden. */
export function useNow(ms = 30_000): number {
  const visible = useVisible();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!visible) return;
    const update = () => setNow(Date.now());
    const first = setTimeout(update);
    const t = setInterval(update, ms);
    return () => {
      clearTimeout(first);
      clearInterval(t);
    };
  }, [ms, visible]);
  return now;
}
