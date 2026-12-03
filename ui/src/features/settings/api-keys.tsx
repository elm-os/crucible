"use client";

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertDialogTrigger, createAlertDialogController } from "@ui-sdk/react/alert-dialog";
import { Button } from "@ui-sdk/react/button";
import { Checkbox, CheckboxGroup, CheckboxIndicator } from "@ui-sdk/react/checkbox";
import {
  createDialogController,
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogContent,
  type DialogController,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@ui-sdk/react/dialog";
import { Field, FieldDescription, FieldError, FieldLabel } from "@ui-sdk/react/field";
import { Input } from "@ui-sdk/react/input";
import { type FormEvent, useState } from "react";
import { createApiKey, listApiKeys, patchApiKey, revokeApiKey } from "@/api/client";
import { asUiError } from "@/api/errors";
import type { ApiKey } from "@/api/generated/ApiKey";
import type { ApiKeyCreate } from "@/api/generated/ApiKeyCreate";
import type { ApiKeyCreated } from "@/api/generated/ApiKeyCreated";
import type { KeyScope } from "@/api/generated/KeyScope";
import type { SessionProject } from "@/api/generated/SessionProject";
import { DialogBody } from "@/components/dialog-body";
import { EmptyState } from "@/components/empty-state";
import { type CopyByCode, FormAlert, failureCopy } from "@/components/form-alert";
import { TickIcon } from "@/components/icons";
import { Section, SectionFrame } from "@/components/section";
import { useAuth } from "@/lib/auth";
import { formatTime } from "@/lib/format";
import { useProject } from "@/lib/project";
import { ConfirmDialog } from "./confirm-dialog";
import { RowsSkeleton } from "./rows-skeleton";
import { ShowOnce } from "./show-once";

const TITLE = "API keys";

const keysKey = (project: string) => [project, "api-keys"];

// What each scope lets a key do (contract 11.3), in the order a key's scopes are sent.
const SCOPES: { value: KeyScope; label: string; about: string }[] = [
  { value: "ingest", label: "Ingest", about: "Send traces and upload media." },
  {
    value: "read",
    label: "Read",
    about: "Read traces, analytics and exports, and use Crucible's MCP server.",
  },
  { value: "write", label: "Write", about: "Add feedback, tags, flags, corrections and comments." },
  { value: "delete", label: "Delete", about: "Ask for traces, users and sessions to be deleted." },
  { value: "sql", label: "SQL", about: "Run queries in the SQL workspace and its API." },
];

const DEFAULT_SCOPES: KeyScope[] = ["ingest", "read", "write"];

function chosenScopes(form: FormData): KeyScope[] {
  const checked = form.getAll("scopes");
  return SCOPES.map((scope) => scope.value).filter((scope) => checked.includes(scope));
}

// The group is required, so a form with no scope checked says so here and sends nothing.
function ScopesField({ defaultValue }: { defaultValue: KeyScope[] }) {
  return (
    <Field>
      <FieldLabel>Scopes</FieldLabel>
      <CheckboxGroup
        name="scopes"
        defaultValue={defaultValue}
        required
        className="flex flex-col gap-3"
      >
        {SCOPES.map((scope) => (
          <Field
            key={scope.value}
            className="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-x-2 gap-y-0.5"
          >
            <Checkbox value={scope.value} className="mt-0.5">
              <CheckboxIndicator>
                <TickIcon aria-hidden="true" />
              </CheckboxIndicator>
            </Checkbox>
            <FieldLabel>{scope.label}</FieldLabel>
            <FieldDescription className="col-start-2">{scope.about}</FieldDescription>
          </Field>
        ))}
      </CheckboxGroup>
      <FieldError match="valueMissing">Choose at least one scope.</FieldError>
    </Field>
  );
}

export function ApiKeysSettings() {
  const auth = useAuth();
  const project = useProject();
  if (auth.mode !== "session") {
    return (
      <SectionFrame title={TITLE}>
        <EmptyState kind="unavailable" title="API keys need a control plane.">
          This server reads its keys from the keys file. Set postgres.url (CRUCIBLE_POSTGRES_URL) to
          create and revoke keys here.
        </EmptyState>
      </SectionFrame>
    );
  }
  const { org, projects } = auth.session;
  const access = projects.find((visible) => visible.id === project);
  if (projects.length === 0) {
    return (
      <SectionFrame title={TITLE}>
        {org.role === "owner" || org.role === "admin" ? (
          <EmptyState kind="first-use" title="This organization has no projects.">
            API keys belong to a project. Create one with New project, and its keys page opens here.
          </EmptyState>
        ) : (
          <EmptyState kind="unavailable" title="You aren't in any project.">
            Ask an organization owner or admin to add you to one.
          </EmptyState>
        )}
      </SectionFrame>
    );
  }
  if (access === undefined) {
    return (
      <SectionFrame title={TITLE}>
        <EmptyState kind="unavailable" title="This project isn't available to you.">
          Choose one of your projects in the project menu.
        </EmptyState>
      </SectionFrame>
    );
  }
  // Listing keys needs the same permission as changing them (contract 12.6), so nothing is fetched.
  if (!access.permissions.includes("manage")) {
    return (
      <SectionFrame title={TITLE}>
        <EmptyState kind="unavailable" title="Only project admins manage API keys.">
          Ask an admin of {access.name} for a key, or for the admin role on the project.
        </EmptyState>
      </SectionFrame>
    );
  }
  return <ApiKeysSection project={access} />;
}

function ApiKeysSection({ project }: { project: SessionProject }) {
  const query = useQuery({
    queryKey: keysKey(project.id),
    queryFn: ({ signal }) => listApiKeys(project.id, signal),
  });
  return (
    <Section
      title={`API keys for ${project.name}`}
      label="API keys"
      query={query}
      actions={<CreateKeyDialog project={project} />}
      skeleton={<RowsSkeleton />}
      isEmpty={(list) => list.data.length === 0}
      empty={
        <EmptyState kind="first-use" title="No API keys yet.">
          Create a key to send traces to {project.name}, or to read its data from scripts.
        </EmptyState>
      }
    >
      {(list) => <KeysTable keys={list.data} project={project} asOf={query.dataUpdatedAt} />}
    </Section>
  );
}

function keyStatus(key: ApiKey, asOf: number): "Active" | "Expired" | "Revoked" {
  if (key.revoked_at !== null) return "Revoked";
  if (key.expires_at !== null && Date.parse(key.expires_at) <= asOf) return "Expired";
  return "Active";
}

const REVOKE_COPY: CopyByCode = {
  precondition_failed: {
    title: "This key changed since the list loaded.",
    detail: "The list is up to date now. Close this, check the key, then revoke it again.",
  },
};

function KeysTable({
  keys,
  project,
  asOf,
}: {
  keys: ApiKey[];
  project: SessionProject;
  asOf: number;
}) {
  const queryClient = useQueryClient();
  const [revoke] = useState(() => createAlertDialogController<ApiKey>());
  const [edit] = useState(() => createDialogController<ApiKey>());
  const refresh = () => queryClient.invalidateQueries({ queryKey: keysKey(project.id) });

  // A key that is already gone needs nothing more; one that changed needs the fresh version first.
  const revokeOne = async (key: ApiKey) => {
    try {
      await revokeApiKey(project.id, key);
    } catch (error) {
      const failure = asUiError(error);
      if (failure.kind !== "not_found") {
        if (failure.code === "precondition_failed") await refresh();
        throw error;
      }
    }
    await refresh();
  };

  return (
    <>
      {/* `relative` keeps the visually hidden labels in the rows inside the scroller; positioned
          against the page instead, they widen it on a phone. */}
      <div className="relative overflow-x-auto">
        <table className="w-full min-w-[44rem] text-start text-data">
          <thead>
            <tr className="text-label text-ink-soft">
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Public key
              </th>
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Note
              </th>
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Scopes
              </th>
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Last used
              </th>
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Status
              </th>
              <th scope="col" className="h-8 text-start font-medium">
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {keys.map((key) => {
              const status = keyStatus(key, asOf);
              return (
                <tr key={key.id} className="h-10 border-t border-ash-border">
                  <td className="pe-4 font-mono">{key.public_key}</td>
                  <td className="max-w-60 truncate pe-4">{key.note}</td>
                  <td className="pe-4">{key.scopes.join(", ")}</td>
                  <td className="pe-4 whitespace-nowrap">
                    {key.last_used_at === null ? "Never" : formatTime(key.last_used_at)}
                  </td>
                  <td className="pe-4">{status}</td>
                  <td className="text-end">
                    {status === "Active" ? (
                      <div className="flex justify-end gap-3">
                        <DialogTrigger controller={edit} payload={key} className="text-data">
                          Edit scopes <span className="sr-only">{key.public_key}</span>
                        </DialogTrigger>
                        <AlertDialogTrigger controller={revoke} payload={key} className="text-data">
                          Revoke <span className="sr-only">{key.public_key}</span>
                        </AlertDialogTrigger>
                      </div>
                    ) : null}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      <EditScopesDialog controller={edit} keys={keys} project={project.id} />
      <ConfirmDialog
        controller={revoke}
        question={(key) => (key?.note ? `Revoke the key "${key.note}"?` : "Revoke this key?")}
        description="Apps that use it stop being able to send or read data within seconds. This can't be undone."
        confirm="Revoke key"
        pending="Revoking"
        agentConfirm="Revokes the API key; apps that use it stop working"
        failed="Couldn't revoke the key."
        copy={REVOKE_COPY}
        run={revokeOne}
      />
    </>
  );
}

const EDIT_COPY: CopyByCode = {
  precondition_failed: {
    title: "This key changed since the list loaded.",
    detail: "The list is up to date now. Check the key's scopes, then save again.",
  },
};

// One dialog for the table: each row's Edit scopes opens it with that key.
function EditScopesDialog({
  controller,
  keys,
  project,
}: {
  controller: DialogController<ApiKey>;
  keys: ApiKey[];
  project: string;
}) {
  const queryClient = useQueryClient();
  const refresh = () => queryClient.invalidateQueries({ queryKey: keysKey(project) });
  const save = useMutation({
    mutationFn: ({ key, scopes }: { key: ApiKey; scopes: KeyScope[] }) =>
      patchApiKey(project, key, { scopes }),
    onSuccess: async () => {
      await refresh();
      controller.close();
    },
    onError: async (error) => {
      if (asUiError(error).code === "precondition_failed") await refresh();
    },
  });
  const failure = save.isError ? asUiError(save.error) : null;

  return (
    <Dialog
      controller={controller}
      onOpenChangeComplete={(open) => {
        if (!open) save.reset();
      }}
    >
      <DialogBackdrop />
      <DialogContent<ApiKey>>
        {(state) => {
          if (state.payload === undefined) return null;
          // The list's copy of the key: after a refresh it carries the version the next save sends.
          const opened = state.payload;
          const key = keys.find((row) => row.id === opened.id) ?? opened;
          return (
            <>
              <div className="flex flex-col gap-2">
                <DialogTitle className="wrap-anywhere">
                  Edit the scopes of {key.note || key.public_key}
                </DialogTitle>
                <DialogDescription>
                  Apps that use this key gain or lose these permissions within seconds.
                </DialogDescription>
              </div>
              <form
                className="flex min-h-0 flex-col gap-4"
                onSubmit={(event) => {
                  event.preventDefault();
                  const scopes = chosenScopes(new FormData(event.currentTarget));
                  if (!save.isPending) save.mutate({ key, scopes });
                }}
                onInput={() => {
                  if (failure) save.reset();
                }}
              >
                <DialogBody>
                  {/* A new version means the key changed: the boxes start again from its stored scopes. */}
                  <ScopesField key={`${key.id}-${key.version}`} defaultValue={key.scopes} />
                </DialogBody>
                {failure ? (
                  <FormAlert copy={failureCopy(failure, "Couldn't save the scopes.", EDIT_COPY)} />
                ) : null}
                <div className="flex justify-end gap-2">
                  <DialogClose>Cancel</DialogClose>
                  <Button
                    type="submit"
                    data-variant="solid"
                    disabled={save.isPending}
                    focusableWhenDisabled
                    aria-busy={save.isPending}
                  >
                    {save.isPending ? "Saving the scopes" : "Save scopes"}
                  </Button>
                </div>
              </form>
            </>
          );
        }}
      </DialogContent>
    </Dialog>
  );
}

function CreateKeyDialog({ project }: { project: SessionProject }) {
  const queryClient = useQueryClient();
  const create = useMutation({
    mutationFn: (body: ApiKeyCreate) => createApiKey(project.id, body),
    onSuccess: () => queryClient.invalidateQueries({ queryKey: keysKey(project.id) }),
  });
  const failure = create.isError ? asUiError(create.error) : null;

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const note = String(form.get("note")).trim();
    const scopes = chosenScopes(form);
    create.mutate(note ? { scopes, note } : { scopes });
  };

  return (
    <Dialog
      onOpenChangeComplete={(open) => {
        // The secret shows once: closing forgets it.
        if (!open) create.reset();
      }}
    >
      <DialogTrigger className="text-data">Create key</DialogTrigger>
      <DialogBackdrop />
      <DialogContent>
        {create.isSuccess ? (
          <NewKey created={create.data} />
        ) : (
          <>
            <div className="flex flex-col gap-2">
              <DialogTitle>Create an API key for {project.name}</DialogTitle>
              <DialogDescription>
                Choose what the key may do. You can change it later with Edit scopes.
              </DialogDescription>
            </div>
            <form
              className="flex min-h-0 flex-col gap-4"
              onSubmit={submit}
              onInput={() => {
                if (failure) create.reset();
              }}
            >
              <DialogBody>
                <Field name="note">
                  <FieldLabel>Note</FieldLabel>
                  <Input autoComplete="off" />
                  <FieldDescription>
                    Optional. What uses this key, like checkout-service.
                  </FieldDescription>
                </Field>
                <ScopesField defaultValue={DEFAULT_SCOPES} />
              </DialogBody>
              {failure ? (
                <FormAlert copy={failureCopy(failure, "Couldn't create the key.")} />
              ) : null}
              <div className="flex justify-end gap-2">
                <DialogClose>Cancel</DialogClose>
                <Button
                  type="submit"
                  data-variant="solid"
                  disabled={create.isPending}
                  aria-busy={create.isPending}
                >
                  {create.isPending ? "Creating the key" : "Create key"}
                </Button>
              </div>
            </form>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}

function NewKey({ created }: { created: ApiKeyCreated }) {
  return (
    <>
      <div className="flex flex-col gap-2">
        <DialogTitle>Copy your secret key</DialogTitle>
        <DialogDescription>
          You won&apos;t see this secret key again: Crucible keeps only a hash of it. Store it
          somewhere safe, like your app&apos;s secret store, before you close this.
        </DialogDescription>
      </div>
      <ShowOnce label="Secret key" value={created.secret_key} copyLabel="Copy secret key" />
      <ShowOnce label="Public key" value={created.key.public_key} copyLabel="Copy public key" />
      <div className="flex justify-end">
        <DialogClose data-variant="solid">Done</DialogClose>
      </div>
    </>
  );
}
