import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import App from "./App";
import { Modal } from "./components/Modal";
import { createMockBackend } from "./lib/mockBackend";

describe("App", () => {
  it("shows the MOCK BACKEND ribbon only when the mock is active", async () => {
    const { unmount } = render(<App backend={createMockBackend({ delayMs: 0 })} mock />);
    expect(screen.getByText("MOCK BACKEND")).toBeInTheDocument();
    unmount();
    render(<App backend={createMockBackend({ delayMs: 0 })} mock={false} />);
    expect(screen.queryByText("MOCK BACKEND")).not.toBeInTheDocument();
  });

  it("navigates between every screen with landmarks in place", async () => {
    const user = userEvent.setup();
    render(<App backend={createMockBackend({ delayMs: 0, joinMs: 0 })} mock={false} />);
    expect(screen.getByRole("navigation", { name: "Main" })).toBeInTheDocument();
    expect(screen.getByRole("main")).toBeInTheDocument();
    expect(await screen.findByText("Private game servers for you and your friends")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Dashboard" })).toHaveAttribute("aria-current", "page");

    await user.click(screen.getByRole("button", { name: "Servers" }));
    expect(screen.getByRole("heading", { level: 1, name: "Servers" })).toHaveFocus();
    await user.click(screen.getByRole("button", { name: "Host" }));
    expect(screen.getByRole("heading", { level: 1, name: "Host" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /^People/ }));
    expect(screen.getByRole("heading", { level: 1, name: "People" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Host admin" }));
    expect(screen.getByRole("heading", { level: 1, name: "Host admin" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Settings" }));
    expect(screen.getByRole("heading", { level: 1, name: "Settings" })).toBeInTheDocument();
  });

  it("People -> Import invitation opens the import dialog on the Servers screen", async () => {
    const user = userEvent.setup();
    render(<App backend={createMockBackend({ delayMs: 0, joinMs: 0 })} mock={false} />);
    await user.click(screen.getByRole("button", { name: /^People/ }));
    await user.click(await screen.findByRole("button", { name: "Import invitation" }));
    expect(screen.getByRole("heading", { level: 1, name: "Servers" })).toBeInTheDocument();
    expect(screen.getByRole("dialog", { name: "Import invitation" })).toBeInTheDocument();
  });
});

describe("Modal", () => {
  it("opens a native dialog with an initial focus target and delegates dismissal to its caller", () => {
    let closed = 0;
    render(
      <Modal title="Hello" onClose={() => closed++}>
        <input aria-label="first field" data-autofocus />
      </Modal>,
    );
    const dialog = screen.getByRole("dialog", { name: "Hello" });
    expect(dialog).toHaveAttribute("open");
    expect(screen.getByRole("textbox", { name: "first field" })).toHaveAttribute("autofocus");
    expect(fireEvent(dialog, new Event("cancel", { cancelable: true }))).toBe(false);
    expect(closed).toBe(1);
    expect(dialog).toHaveAttribute("open");
  });
});
