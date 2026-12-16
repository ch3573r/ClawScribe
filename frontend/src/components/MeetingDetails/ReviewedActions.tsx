"use client";

import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { DateInput } from "@/components/ui/date-input";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Textarea } from "@/components/ui/textarea";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { ResolvedSummarySource } from "./SummarySources";
import type { MeetingExportHistory } from "@/services/microsoftExportService";
import { exportedActionNotice } from "@/lib/meeting-follow-through";

interface ReviewedAction {
  id: string;
  title: string;
  details?: string | null;
  owner: string | null;
  dueDate: string | null;
  /** The due value as the notes wrote it when it is not a date ("bis Freitag").
   * Read-only; present only when the core sent it, and sent back unchanged. */
  dueText?: string;
  done: boolean;
  sourceKey: string | null;
  source?: { key: string };
  legacyAction: { id: string; titleHash: string } | null;
}

type DismissedSuggestion = { id: string; legacyAction: NonNullable<ReviewedAction["legacyAction"]> };

function message(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function ReviewedActions({ open, onOpenChange, meetingId, getMarkdown, onReturnFocus, targetActionId, actionRequest }: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  meetingId: string;
  getMarkdown: () => Promise<string>;
  onReturnFocus?: () => void;
  targetActionId?: string | null;
  actionRequest?: string | null;
}) {
  const [actions, setActions] = useState<ReviewedAction[]>([]);
  const [dismissed, setDismissed] = useState<DismissedSuggestion[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [revision, setRevision] = useState("");
  const [history, setHistory] = useState<MeetingExportHistory[]>([]);
  const [historyError, setHistoryError] = useState(false);
  const [reload, setReload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [source, setSource] = useState<{ actionId: string; passage: ResolvedSummarySource } | null>(null);
  // Rows the user unticked are left out when saving, like Remove.
  const [excluded, setExcluded] = useState<Set<string>>(() => new Set());
  const [expanded, setExpanded] = useState<Set<string>>(() => new Set());
  const pending = useRef(false);

  useEffect(() => {
    if (!open) return;
    let active = true;
    setActions([]);
    setDismissed([]);
    setLoaded(false);
    setError("");
    setNotice("");
    setSource(null);
    setExcluded(new Set());
    setExpanded(new Set());
    setHistory([]);
    setHistoryError(false);
    void invoke<MeetingExportHistory[]>("get_meeting_export_history", { meetingId }).then(items => {
      if (active) setHistory(items);
    }).catch(() => { if (active) setHistoryError(true); });
    void invoke<{ actions: ReviewedAction[]; revision: string }>("get_reviewed_action_editor", { meetingId }).then(result => {
      if (!active) return;
      setActions(result.actions);
      setRevision(result.revision);
      setLoaded(true);
    }).catch(error => { if (active) setError(message(error)); });
    return () => { active = false; };
  }, [open, meetingId, reload]);

  useEffect(() => {
    if (!open || !loaded || !targetActionId) return;
    (document.getElementById(`action-done-${targetActionId}`) ?? document.getElementById(`action-title-${targetActionId}`))?.focus();
  }, [open, loaded, targetActionId, actionRequest]);

  function update(id: string, patch: Partial<ReviewedAction>) {
    setActions(previous => previous.map(action => action.id === id ? { ...action, ...patch } : action));
  }

  async function run(work: () => Promise<void>) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    try { await work(); }
    catch (error) { setError(message(error)); }
    finally {
      pending.current = false;
      setBusy(false);
    }
  }

  function importSuggestions() {
    void run(async () => {
      const suggestions = await invoke<ReviewedAction[]>("suggest_meeting_actions", { meetingId, markdown: await getMarkdown(), reviewed: actions, dismissed });
      const additional = suggestions.slice(0, 250 - actions.length);
      setActions([...actions, ...additional]);
      if (!additional.length) setNotice("No new action suggestions found in the meeting summary.");
      else setNotice(`${additional.length} suggestions added. Review them and save your actions.`);
    });
  }

  function addAction() {
    setActions(previous => [...previous, { id: globalThis.crypto.randomUUID(), title: "", owner: null, dueDate: null, done: false, sourceKey: null, legacyAction: null }]);
  }

  function toggle(set: Set<string>, id: string, on: boolean) {
    const next = new Set(set);
    if (on) next.add(id); else next.delete(id);
    return next;
  }

  function removeAction(action: ReviewedAction) {
    const { id, legacyAction } = action;
    if (legacyAction) setDismissed(previous => [...previous, { id, legacyAction }]);
    setActions(rows => rows.filter(row => row.id !== id));
    setExcluded(set => toggle(set, id, false));
  }

  const kept = actions.filter(action => !excluded.has(action.id));
  const keptDismissed = [...dismissed, ...actions.flatMap(action =>
    excluded.has(action.id) && action.legacyAction ? [{ id: action.id, legacyAction: action.legacyAction }] : [])];

  function inspectSource(action: ReviewedAction) {
    void run(async () => {
      setSource(null);
      const passage = await invoke<ResolvedSummarySource>("resolve_reviewed_action_source", { meetingId, actionId: action.id, key: action.sourceKey });
      setSource({ actionId: action.id, passage });
    });
  }

  const exportedTo = (action: ReviewedAction) =>
    [...new Set(history.filter(item => item.actionId === action.id && item.status === "succeeded").map(item => item.destination))];

  return <Dialog open={open} onOpenChange={value => { if (!pending.current) onOpenChange(value); }}>
    <DialogContent className="flex max-h-[85vh] flex-col sm:max-w-4xl" onCloseAutoFocus={event => {
      if (onReturnFocus) {
        event.preventDefault();
        onReturnFocus();
      }
    }}>
      <DialogHeader>
        <DialogTitle>Meeting actions</DialogTitle>
        <DialogDescription>Save reviewed follow-ups with this meeting. After export, a task is changed and completed in Planner or Microsoft To Do.</DialogDescription>
      </DialogHeader>
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      {!loaded && (error
        ? <Button type="button" variant="outline" onClick={() => setReload(value => value + 1)}>Retry loading</Button>
        : <p role="status" className="text-sm text-muted-foreground">Loading meeting actions…</p>)}
      {loaded && <form className="flex min-h-0 flex-1 flex-col gap-3" onSubmit={event => {
        event.preventDefault();
        void run(async () => {
          await invoke("save_reviewed_meeting_actions", { meetingId, actions: kept, dismissed: keptDismissed, expectedRevision: revision });
          onOpenChange(false);
        });
      }}>
        <div className="flex flex-wrap items-center gap-2">
          <Button type="button" variant="outline" disabled={busy || actions.length >= 250} onClick={addAction}>Add action</Button>
          <Button type="button" variant="outline" disabled={busy || actions.length >= 250} onClick={importSuggestions}>Add summary suggestions</Button>
          {actions.length > 1 && <div className="ml-auto flex items-center gap-1">
            <Button type="button" variant="ghost" size="sm" disabled={busy || excluded.size === 0} onClick={() => setExcluded(new Set())}>Select all</Button>
            <Button type="button" variant="ghost" size="sm" disabled={busy || excluded.size === actions.length} onClick={() => setExcluded(new Set(actions.map(action => action.id)))}>Select none</Button>
          </div>}
        </div>
        {notice && <p role="status" className="text-sm text-muted-foreground">{notice}</p>}
        {historyError && <p role="status" className="text-sm text-muted-foreground">Export history is unavailable. You can still edit your actions.</p>}
        {targetActionId && !actions.some(action => action.id === targetActionId) && <p role="status" className="text-sm text-muted-foreground">The selected action is no longer saved.</p>}
        {!actions.length && <p className="text-sm text-muted-foreground">No actions saved for this meeting.</p>}
        {actions.length > 0 && <div className="min-h-0 flex-1 overflow-y-auto rounded-md border border-border">
          <div aria-hidden="true" className="sticky top-0 z-10 grid grid-cols-[1.5rem_minmax(0,1fr)_9rem_10rem_2.5rem_2rem] items-center gap-2 border-b border-border bg-background px-2 py-1.5 text-xs text-muted-foreground">
            <span>Keep</span><span>Task</span><span>Owner</span><span>Due</span><span>Done</span><span />
          </div>
          <ul>{actions.map(action => {
            const keep = !excluded.has(action.id);
            const open = expanded.has(action.id);
            const name = action.title || "blank action";
            const exported = exportedTo(action);
            // An exported task lives in Microsoft 365: nothing changed here would reach it.
            const locked = exported.length > 0;
            return <li key={action.id} className={`border-b border-border last:border-b-0 ${keep ? "" : "bg-muted/40"}`}>
              <fieldset disabled={busy} className="grid grid-cols-[1.5rem_minmax(0,1fr)_9rem_10rem_2.5rem_2rem] items-center gap-2 px-2 py-1.5">
                <Checkbox aria-label={`Keep ${name}`} checked={keep} onCheckedChange={checked => setExcluded(set => toggle(set, action.id, checked !== true))} />
                <div className="min-w-0">
                  <Input id={`action-title-${action.id}`} aria-label="Task" required={keep} readOnly={locked} aria-describedby={locked ? `action-exported-${action.id}` : undefined} maxLength={255} value={action.title}
                    className={`h-8 ${keep ? "" : "text-muted-foreground line-through"} ${locked ? "bg-muted/40" : ""}`}
                    onChange={event => update(action.id, { title: event.target.value })} />
                  {locked && <p id={`action-exported-${action.id}`} className="mt-0.5 truncate text-xs text-muted-foreground">{exportedActionNotice(exported)}</p>}
                </div>
                <Input id={`action-owner-${action.id}`} aria-label="Owner" placeholder={locked ? "" : "Owner"} readOnly={locked} maxLength={160} className={locked ? "h-8 bg-muted/40" : "h-8"} value={action.owner ?? ""} onChange={event => update(action.id, { owner: event.target.value })} />
                <div className="min-w-0">
                  <DateInput id={`action-date-${action.id}`} aria-label="Due date" className="h-8" disabled={locked} value={action.dueDate}
                    aria-describedby={!action.dueDate && action.dueText ? `action-due-text-${action.id}` : undefined}
                    onChange={dueDate => update(action.id, { dueDate })} />
                  {!action.dueDate && action.dueText && <p id={`action-due-text-${action.id}`} className="mt-0.5 break-words text-xs text-muted-foreground">As written: {action.dueText}</p>}
                </div>
                {locked
                  ? <span aria-hidden="true" className="justify-self-center text-muted-foreground">–</span>
                  : <Checkbox id={`action-done-${action.id}`} aria-label={`Done: ${name}`} className="justify-self-center" checked={action.done} onCheckedChange={checked => update(action.id, { done: checked === true })} />}
                <Button type="button" variant="ghost" size="icon" className="h-8 w-8" aria-expanded={open} aria-controls={`action-more-${action.id}`}
                  aria-label={open ? `Hide details for ${name}` : `Show details for ${name}`} onClick={() => setExpanded(set => toggle(set, action.id, !open))}>
                  {open ? <ChevronDown aria-hidden="true" /> : <ChevronRight aria-hidden="true" />}
                </Button>
              </fieldset>
              {open && <fieldset id={`action-more-${action.id}`} disabled={busy} className="space-y-2 px-2 pb-3 pl-10">
                <Label htmlFor={`action-details-${action.id}`}>Details</Label>
                <Textarea id={`action-details-${action.id}`} rows={2} maxLength={4000} readOnly={locked} value={action.details ?? ""}
                  onChange={event => update(action.id, { details: event.target.value || null })}
                  onKeyDown={event => {
                    if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
                    event.preventDefault();
                    event.currentTarget.form?.requestSubmit();
                  }} />
                <div className="flex flex-wrap items-center gap-2">
                  {action.sourceKey && <Button type="button" size="sm" variant="ghost" onClick={() => inspectSource(action)}>View source</Button>}
                  <Button type="button" size="sm" variant="ghost" className="ml-auto" aria-label={action.title ? `Remove ${action.title}` : "Remove blank action"} onClick={() => removeAction(action)}>Remove</Button>
                </div>
                {source?.actionId === action.id && <div className="space-y-2">
                  {source.passage.stale && <p role="status" className="text-sm text-muted-foreground">{action.source && !action.legacyAction
                    ? "This passage has changed since the task was marked."
                    : "This passage has changed since the action was suggested."}</p>}
                  <blockquote className="whitespace-pre-wrap break-words border-l-2 border-primary pl-3 text-sm">{source.passage.text}</blockquote>
                </div>}
              </fieldset>}
            </li>;
          })}</ul>
        </div>}
        <DialogFooter className="items-center gap-2">
          {actions.length > 0 && <p className="mr-auto text-xs text-muted-foreground" role="status">{kept.length} of {actions.length} selected</p>}
          <Button type="button" variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>Cancel</Button>
          <Button type="submit" disabled={busy || kept.some(action => !action.title.trim())}>Save actions</Button>
        </DialogFooter>
      </form>}
    </DialogContent>
  </Dialog>;
}
