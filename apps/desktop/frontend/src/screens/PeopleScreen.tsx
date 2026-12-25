import { useState } from "react";
import { Button } from "../components/Button";
import { ConfirmDialog } from "../components/ConfirmDialog";
import { CopyButton } from "../components/CopyButton";
import { DeviceList } from "../components/DeviceList";
import { ErrorState } from "../components/ErrorState";
import { Field, inputCls } from "../components/Field";
import { Header } from "../components/Header";
import { HostHistory } from "../components/HostHistory";
import { InvitationExpiry } from "../components/InvitationExpiry";
import { Modal } from "../components/Modal";
import { RenameDeviceModal } from "../components/RenameDeviceModal";
import { ReplaceInvitationModal } from "../components/ReplaceInvitationModal";
import { RequestInstructions } from "../components/RequestInstructions";
import { Skeleton } from "../components/Skeleton";
import { Timestamp } from "../components/Timestamp";
import { shortKey } from "../lib/format";
import { useNav } from "../lib/nav";
import { useAppState, useStore } from "../lib/store";
import type { HostedDevice, PendingDevice } from "../lib/types";
import { hostingError, LEGACY_AGENT_UPDATE, useHostedGames, useLinkedGames } from "../lib/useHostedGames";

function PendingRequests({ pending, busy, onReview, onDismiss }: {
  pending: PendingDevice[];
  busy: boolean;
  onReview: (request: PendingDevice) => void;
  onDismiss?: (request: PendingDevice) => void;
}) {
  if (pending.length === 0) return null;
  return (
    <>
      <h4 className="mt-4 text-xs font-semibold text-muted">Incoming join requests</h4>
      <ul className="mt-1 divide-y divide-line">
        {pending.map((request) => (
          <li key={request.id} className="flex flex-wrap items-center justify-between gap-2 py-2">
            <p className="text-sm"><code>{shortKey(request.publicKey)}</code> · <span className="text-xs text-muted">Seen <Timestamp value={request.lastSeen} /></span></p>
            <div className="flex flex-wrap gap-2">
              <Button size="sm" disabled={busy} onClick={() => onReview(request)}>Review request</Button>
              {onDismiss && <Button size="sm" variant="ghost" disabled={busy} onClick={() => onDismiss(request)}>Dismiss</Button>}
            </div>
          </li>
        ))}
      </ul>
    </>
  );
}

interface Game {
  id: string;
  name: string;
  /** Set for a game on the linked node: proves which of its games is meant. */
  serverFingerprint?: string;
}

export function PeopleScreen() {
  const { ready, identity } = useAppState();
  const { backend, retryLoad } = useStore();
  const { go } = useNav();
  const hosted = useHostedGames(backend);
  const linked = useLinkedGames(backend, 5000);
  const linkedGames = (linked.games ?? []).filter((game) => game.serverFingerprint || game.legacyAgent);
  const [approval, setApproval] = useState<{ game: Game; request?: PendingDevice }>();
  const legacyApproval = Boolean(approval?.game.serverFingerprint) && linkedGames.some((game) => game.id === approval?.game.id && game.legacyAgent);
  const [publicKey, setPublicKey] = useState("");
  const [label, setLabel] = useState("");
  const [revoking, setRevoking] = useState<{ game: Game; device: HostedDevice }>();
  const [renaming, setRenaming] = useState<{ game: Game; device: HostedDevice }>();
  const [replacing, setReplacing] = useState<Game>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  // Which section the last action belongs to, so that its result shows there.
  const [onNode, setOnNode] = useState(false);
  // A dialog covers the page, so it shows its own error.
  const dialog = approval || renaming || replacing;

  async function act(action: () => Promise<void>, message: string, game?: Game) {
    const { refresh } = game?.serverFingerprint ? linked : hosted;
    setOnNode(Boolean(game?.serverFingerprint));
    setBusy(true);
    setNotice("");
    setError("");
    try {
      await action();
      await refresh();
      setNotice(message);
    } catch (e) {
      setError(hostingError(e));
    } finally {
      setBusy(false);
    }
  }

  function open(show: () => void) {
    setError("");
    setNotice("");
    show();
  }

  function askApproval(game: Game, request?: PendingDevice) {
    open(() => {
      setPublicKey(request?.publicKey ?? "");
      setLabel("");
      setApproval({ game, request });
    });
  }

  function approve() {
    if (busy || !approval || legacyApproval || !publicKey.trim()) return;
    const { game, request } = approval;
    void act(async () => {
      if (request && game.serverFingerprint) {
        await backend.approveLinkedRequest(game.id, game.serverFingerprint, request, label.trim());
      } else if (request) {
        await backend.approveHostedRequest(game.id, request.id, label.trim());
      } else {
        await backend.approveHostedDevice(game.id, publicKey.trim(), label.trim());
      }
      setApproval(undefined);
    }, request ? `Device approved for ${game.name}. Your friend can join now. If GameLink does not connect them by itself, ask them to press Join again.` : `Device approved for ${game.name}.`, game);
  }

  function revoke({ game, device }: { game: Game; device: HostedDevice }) {
    const { serverFingerprint } = game;
    return serverFingerprint
      // The node answers as soon as the change is saved and then applies it.
      ? act(() => backend.revokeLinkedDevice(game.id, serverFingerprint, device.publicKey), `Device revoked from ${game.name}. Its sessions end within a few seconds.`, game)
      : act(() => backend.revokeHostedDevice(game.id, device.publicKey), `Device revoked from ${game.name}.`);
  }

  function rename({ game, device }: { game: Game; device: HostedDevice }, name: string) {
    void act(async () => {
      if (game.serverFingerprint) await backend.renameLinkedDevice(game.id, game.serverFingerprint, device.publicKey, name);
      else await backend.renameHostedDevice(game.id, device.publicKey, name);
      setRenaming(undefined);
    }, name ? `Device renamed to ${name}.` : "Device name removed.", game);
  }

  function replaceInvitation(game: Game, expiresInHours: number | null) {
    void act(async () => {
      if (game.serverFingerprint) await backend.replaceLinkedInvitation(game.id, game.serverFingerprint, expiresInHours);
      else await backend.replaceHostedInvitation(game.id, expiresInHours);
      setReplacing(undefined);
    }, `Invitation replaced for ${game.name}. Copy the new one and send it to your friends.`, game);
  }

  const result = (
    <>
      {!dialog && error && <p role="alert" className="mt-3 text-sm text-danger">{error}</p>}
      {notice && <p role="status" className="mt-3 text-sm text-accent">{notice}</p>}
    </>
  );

  return (
    <>
      <Header title="People" subtitle="Approve devices for the games you host and share your own public key." />
      <div className="space-y-5">
        <section aria-labelledby="game-access" className="rounded-xl border border-line bg-surface p-5">
          <div className="flex items-start justify-between gap-3">
            <h2 id="game-access" className="font-semibold">Access to your hosted games</h2>
            <Button variant="ghost" size="sm" onClick={() => go("host")}>Go to Host</Button>
          </div>
          {!onNode && result}
          {hosted.error && <p role="alert" className="mt-3 text-sm text-danger">{hosted.error}</p>}
          {hosted.games && (hosted.games.length === 0 ? <p className="mt-3 text-sm text-muted">No games hosted on this PC.</p> : (
            <div className="mt-2 divide-y divide-line">
              {hosted.games.map((game) => (
                <article key={game.id} aria-labelledby={`access-${game.id}`} className="py-4">
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <h3 id={`access-${game.id}`} className="min-w-0 font-medium [overflow-wrap:anywhere]">{game.name}</h3>
                    {game.paused && <span className="rounded bg-warn/15 px-1.5 py-0.5 text-xs text-warn">Sharing paused</span>}
                    <div className="flex flex-wrap gap-2">
                      <Button size="sm" variant="ghost" disabled={busy} onClick={() => open(() => setReplacing({ id: game.id, name: game.name }))}>Replace invitation</Button>
                      <Button size="sm" disabled={busy} onClick={() => void act(() => backend.copyHostedInvitation(game.id), "Invitation copied. Share it privately.")}>Copy invitation</Button>
                      <Button size="sm" variant="primary" disabled={busy} onClick={() => askApproval({ id: game.id, name: game.name })}>Approve device</Button>
                    </div>
                  </div>
                  <InvitationExpiry expiresAt={game.expiresAt} />
                  <PendingRequests pending={game.pending} busy={busy}
                    onReview={(request) => askApproval({ id: game.id, name: game.name }, request)}
                    onDismiss={(request) => void act(() => backend.dismissHostedRequest(game.id, request.id), "Join request dismissed.")}
                  />
                  <DeviceList devices={game.approved} busy={busy}
                    onRename={(device) => open(() => setRenaming({ game: { id: game.id, name: game.name }, device }))}
                    onRevoke={(device) => setRevoking({ game: { id: game.id, name: game.name }, device })}
                  />
                </article>
              ))}
            </div>
          ))}
          {!hosted.games && !hosted.error && <p role="status" className="mt-3 text-sm text-muted">Loading game access…</p>}
        </section>

        {(linkedGames.length > 0 || linked.error || linked.refreshing) && (
          <section aria-labelledby="linked-access" className="rounded-xl border border-line bg-surface p-5">
            <h2 id="linked-access" className="font-semibold">Access to games on your linked node</h2>
            {onNode && result}
            {linked.refreshing && <p role="status" className="mt-3 text-sm text-muted">Refreshing…</p>}
            {linked.error && <p role="alert" className="mt-3 text-sm text-danger">Could not read linked game access. {linked.error}</p>}
            <div className="mt-2 divide-y divide-line">
              {linkedGames.map((game) => {
                const target = { id: game.id, name: game.name, serverFingerprint: game.serverFingerprint ?? undefined };
                const manageable = !game.legacyAgent && Boolean(game.serverFingerprint) && Boolean(game.manageable);
                return (
                  <article key={game.id} aria-labelledby={`linked-access-${game.id}`} className="py-4">
                    <div className="flex flex-wrap items-center justify-between gap-3">
                      <h3 id={`linked-access-${game.id}`} className="min-w-0 font-medium [overflow-wrap:anywhere]">{game.name}</h3>
                      {manageable && !game.disabled && (
                        <div className="flex flex-wrap gap-2">
                          <Button size="sm" variant="ghost" disabled={busy} onClick={() => open(() => setReplacing(target))}>Replace invitation</Button>
                          {game.canCopyInvitation && <Button size="sm" disabled={busy} onClick={() => void act(() => backend.copyLinkedInvitation(game.id, target.serverFingerprint ?? ""), "Invitation copied. Share it privately.", target)}>Copy invitation</Button>}
                        </div>
                      )}
                    </div>
                    <InvitationExpiry expiresAt={game.expiresAt} />
                    {game.legacyAgent && <p className="mt-1 text-sm text-muted">{LEGACY_AGENT_UPDATE}</p>}
                    <PendingRequests pending={game.pending ?? []} busy={busy || Boolean(game.legacyAgent)}
                      onReview={(request) => askApproval(target, request)}
                      onDismiss={(request) => void act(() => backend.dismissLinkedRequest(game.id, target.serverFingerprint ?? "", request), "Join request dismissed.", target)}
                    />
                    {manageable && game.devices ? (
                      <DeviceList devices={game.devices} busy={busy}
                        onRename={(device) => open(() => setRenaming({ game: target, device }))}
                        onRevoke={(device) => setRevoking({ game: target, device })}
                      />
                    ) : (
                      <p className="mt-1 text-xs text-muted">
                        {game.approvedDevices} approved {game.approvedDevices === 1 ? "device" : "devices"}
                        {!game.legacyAgent && game.approvedDevices > 0 && (manageable
                          ? ". This node has too many to list here. Use gamelink-agent devices on the node to rename or remove them."
                          : ". To rename or remove devices here, update the GameLink agent on this node.")}
                      </p>
                    )}
                  </article>
                );
              })}
            </div>
          </section>
        )}

        <HostHistory backend={backend} />

        <section aria-labelledby="your-device" className="rounded-xl border border-line bg-surface p-5">
          <h2 id="your-device" className="font-semibold">Your public key</h2>
          <p className="mt-1 text-sm text-muted">Send this key to a game host so they can approve this device.</p>
          {!ready ? (
            <div role="status" aria-label="Loading device key" className="mt-4"><Skeleton className="h-16" /></div>
          ) : identity ? (
            <div className="mt-4 space-y-3">
              <div className="rounded-lg border border-line-strong bg-black/30 px-4 py-3">
                <code className="block font-mono text-sm leading-relaxed break-all select-all" aria-label="Public key">{identity.publicKey}</code>
              </div>
              <CopyButton text={identity.publicKey} label="Copy Public Key" variant="primary" />
            </div>
          ) : (
            <div className="mt-4"><ErrorState variant="inline" title="Could not read this device's key" onRetry={() => void retryLoad()} /></div>
          )}
        </section>
        {identity && <RequestInstructions publicKey={identity.publicKey} onImport={() => go("servers", { openImport: true })} />}
      </div>
      {approval && (
        <Modal title={`Approve a device for ${approval.game.name}`} onClose={() => { if (!busy) setApproval(undefined); }} footer={
          <>
            <Button variant="ghost" disabled={busy} onClick={() => setApproval(undefined)}>Cancel</Button>
            <Button variant="primary" loading={busy} disabled={legacyApproval || !publicKey.trim()} onClick={approve}>Approve device</Button>
          </>
        }>
          <div className="space-y-4">
            <Field label="Device public key" hint="Check the full key with your friend before approving.">
              {({ id, describedBy }) => <textarea id={id} aria-describedby={describedBy} rows={2} className={`${inputCls} resize-none font-mono leading-relaxed break-all`} value={publicKey} readOnly={Boolean(approval.request)} onChange={(e) => setPublicKey(e.target.value.replace(/\s/g, ""))} disabled={busy} autoComplete="off" spellCheck={false} />}
            </Field>
            <Field label="Label (optional)">
              {({ id }) => <input id={id} className={inputCls} value={label} onChange={(e) => setLabel(e.target.value)} disabled={busy} maxLength={64} />}
            </Field>
            {error && <p role="alert" className="text-sm text-danger">{error}</p>}
            {legacyApproval && <p className="text-sm text-muted">{LEGACY_AGENT_UPDATE}</p>}
          </div>
        </Modal>
      )}
      {revoking && (
        <ConfirmDialog title="Revoke device access" message={`Revoke ${revoking.device.label || shortKey(revoking.device.publicKey)} from ${revoking.game.name}? Current sessions will close.`} confirmLabel="Revoke device"
          onClose={() => setRevoking(undefined)} onConfirm={() => {
            setRevoking(undefined);
            return revoke(revoking);
          }} />
      )}
      {renaming && (
        <RenameDeviceModal device={renaming.device} game={renaming.game.name} busy={busy} error={error}
          onRename={(name) => rename(renaming, name)} onClose={() => setRenaming(undefined)} />
      )}
      {replacing && (
        <ReplaceInvitationModal game={replacing.name} busy={busy} error={error}
          onReplace={(hours) => replaceInvitation(replacing, hours)} onClose={() => setReplacing(undefined)} />
      )}
    </>
  );
}
