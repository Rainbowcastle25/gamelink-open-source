import { X } from "lucide-react";
import { useId, useLayoutEffect, useRef, type ReactNode } from "react";
import { cn } from "../lib/format";
import { Toaster } from "./Toaster";

interface Props {
  title: string;
  onClose: () => void;
  children: ReactNode;
  footer?: ReactNode;
  /** Tailwind max-width class; defaults to a medium dialog. */
  width?: string;
}

export function Modal({ title, onClose, children, footer, width = "max-w-xl" }: Props) {
  const titleId = useId();
  const ref = useRef<HTMLDialogElement>(null);

  useLayoutEffect(() => {
    const dialog = ref.current!;
    // React's autoFocus runs at mount, before the dialog is open.
    dialog.querySelector("[data-autofocus]")?.setAttribute("autofocus", "");
    dialog.showModal();
    return () => dialog.close();
  }, []);

  return (
    <dialog
      ref={ref}
      aria-labelledby={titleId}
      className={cn("app-modal m-auto w-[calc(100%-48px)] max-h-[calc(100vh-48px)] overflow-visible text-fg", width)}
      onCancel={(e) => {
        // Let the caller decide whether the current operation can be dismissed.
        e.preventDefault();
        onClose();
      }}
    >
      <div
        className="flex max-h-[calc(100vh-48px)] flex-col overflow-hidden rounded-2xl border border-line-strong bg-surface-2 shadow-pop animate-pop-in"
      >
        <div className="flex items-center justify-between gap-4 border-b border-line px-6 py-4">
          <h2 id={titleId} className="text-[17px] font-semibold tracking-tight">
            {title}
          </h2>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close dialog"
            className="grid size-8 place-items-center rounded-lg text-muted transition-colors duration-150 hover:bg-white/8 hover:text-fg"
          >
            <X className="size-4" aria-hidden />
          </button>
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain px-6 py-5">{children}</div>
        {footer && <div className="flex items-center justify-end gap-2 border-t border-line bg-black/12 px-6 py-3.5">{footer}</div>}
      </div>
      <Toaster />
    </dialog>
  );
}
