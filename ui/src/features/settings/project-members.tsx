"use client";

import { type UseQueryResult, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertDialogTrigger, createAlertDialogController } from "@ui-sdk/react/alert-dialog";
import { Button } from "@ui-sdk/react/button";
import {
  createDialogController,
  Dialog,
  DialogBackdrop,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@ui-sdk/react/dialog";
import { Field, FieldDescription, FieldError, FieldLabel } from "@ui-sdk/react/field";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectLabel,
  SelectTrigger,
  SelectValue,
} from "@ui-sdk/react/select";
import Link from "next/link";
import { useSearchParams } from "next/navigation";
import { type FormEvent, useState } from "react";
import {
  addProjectMember,
  listOrgMembers,
  listProjectMembers,
  removeProjectMember,
  setProjectMemberRole,
} from "@/api/client";
import { asUiError } from "@/api/errors";
import type { OrgMember } from "@/api/generated/OrgMember";
import type { OrgMemberList } from "@/api/generated/OrgMemberList";
import type { ProjectMember } from "@/api/generated/ProjectMember";
import type { ProjectMemberList } from "@/api/generated/ProjectMemberList";
import type { ProjectRole } from "@/api/generated/ProjectRole";
import type { SessionProject } from "@/api/generated/SessionProject";
import { DialogBody } from "@/components/dialog-body";
import { EmptyState } from "@/components/empty-state";
import { type CopyByCode, FormAlert, failureCopy } from "@/components/form-alert";
import { Section } from "@/components/section";
import { scopedHref } from "@/components/shell/nav";
import { ConfirmDialog } from "./confirm-dialog";
import { RowsSkeleton } from "./rows-skeleton";

const membersKey = (project: string) => [project, "members"];
// The Members page's own cache entry, so a role changed there shows in the picker at once.
const ORG_MEMBERS_KEY = ["org", "members"];

const ABOUT =
  "People added here get the role shown on this project. Organization owners and admins are admins of every project. Who else sees this project depends on Project access in Settings > Organization.";

const ROLE_LABEL: Record<ProjectRole, string> = {
  admin: "Admin",
  member: "Member",
  viewer: "Viewer",
};

const ROLE_ITEMS = (["admin", "member", "viewer"] as const).map((role) => ({
  value: role,
  label: ROLE_LABEL[role],
}));

const isProjectRole = (value: unknown): value is ProjectRole =>
  typeof value === "string" && Object.hasOwn(ROLE_LABEL, value);

// Listing members needs the permission that changes them (contract 11.6), so only project admins get here.
export function ProjectMembers({ project, self }: { project: SessionProject; self: string }) {
  const query = useQuery({
    queryKey: membersKey(project.id),
    queryFn: ({ signal }) => listProjectMembers(project.id, signal),
  });
  return (
    <Section
      title="Members"
      query={query}
      // The picker leaves out who is listed, so it waits for the list.
      actions={
        query.data ? <AddMemberDialog project={project} listed={query.data.data} /> : undefined
      }
      skeleton={<RowsSkeleton />}
      isEmpty={(list) => list.data.length === 0}
      empty={
        <EmptyState kind="first-use" title="No one is added to this project.">
          {ABOUT}
        </EmptyState>
      }
    >
      {(list) => <MembersTable members={list.data} project={project} self={self} />}
    </Section>
  );
}

function AddMemberDialog({
  project,
  listed,
}: {
  project: SessionProject;
  listed: ProjectMember[];
}) {
  const [controller] = useState(() => createDialogController());
  return (
    <Dialog controller={controller}>
      <DialogTrigger controller={controller} className="text-data">
        Add member
      </DialogTrigger>
      <DialogBackdrop />
      <DialogContent>
        <AddMemberForm project={project} listed={listed} onAdded={() => controller.close()} />
      </DialogContent>
    </Dialog>
  );
}

function MembersTable({
  members,
  project,
  self,
}: {
  members: ProjectMember[];
  project: SessionProject;
  self: string;
}) {
  const queryClient = useQueryClient();
  const [remove] = useState(() => createAlertDialogController<ProjectMember>());

  // Someone who is already gone needs nothing more: the refreshed list shows it.
  const removeMember = async (member: ProjectMember) => {
    try {
      await removeProjectMember(project.id, member.user_id);
    } catch (error) {
      if (asUiError(error).kind !== "not_found") throw error;
    }
    await queryClient.invalidateQueries({ queryKey: membersKey(project.id) });
  };

  return (
    <div className="flex flex-col gap-3">
      <p className="max-w-prose text-data text-ink-soft">{ABOUT}</p>
      {/* `relative` keeps the visually hidden labels in the rows inside the scroller; positioned
          against the page instead, they widen it on a phone. */}
      <div className="relative overflow-x-auto">
        <table className="w-full min-w-[36rem] text-start text-data">
          <thead>
            <tr className="text-label text-ink-soft">
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Name
              </th>
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Email
              </th>
              <th scope="col" className="h-8 pe-4 text-start font-medium">
                Role
              </th>
              <th scope="col" className="h-8 text-start font-medium">
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {members.map((member) => {
              // Nobody changes or removes their own membership here, which could lock them out of this page.
              const own = member.user_id === self;
              return (
                <tr key={member.user_id} className="border-t border-ash-border">
                  <td className="py-2 pe-4">
                    {member.name}
                    {own ? <span className="ms-1.5 text-ink-soft">(you)</span> : null}
                  </td>
                  <td className="py-2 pe-4">{member.email}</td>
                  <td className="py-2 pe-4">
                    {own ? (
                      ROLE_LABEL[member.role]
                    ) : (
                      <RoleSelect member={member} project={project.id} />
                    )}
                  </td>
                  <td className="py-2 text-end">
                    {own ? null : (
                      <AlertDialogTrigger
                        controller={remove}
                        payload={member}
                        className="text-data"
                      >
                        Remove <span className="sr-only">{member.name}</span>
                      </AlertDialogTrigger>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
      <ConfirmDialog
        controller={remove}
        question={(member) =>
          member
            ? `Remove ${member.name} from ${project.name}?`
            : `Remove this member from ${project.name}?`
        }
        description="They lose the role they have on this project."
        confirm="Remove member"
        pending="Removing"
        agentConfirm="Removes this person from the project"
        failed="Couldn't remove the member."
        run={removeMember}
      />
    </div>
  );
}

function RoleSelect({ member, project }: { member: ProjectMember; project: string }) {
  const queryClient = useQueryClient();
  const change = useMutation({
    mutationFn: (role: ProjectRole) => setProjectMemberRole(project, member.user_id, { role }),
    onSuccess: (updated) =>
      queryClient.setQueryData<ProjectMemberList>(membersKey(project), (list) =>
        list
          ? { data: list.data.map((row) => (row.user_id === updated.user_id ? updated : row)) }
          : list,
      ),
  });
  const failure = change.isError ? asUiError(change.error) : null;
  return (
    <div className="flex flex-col items-start gap-1">
      <Select
        items={ROLE_ITEMS}
        value={change.isPending ? change.variables : member.role}
        readOnly={change.isPending}
        onValueChange={(role) => {
          if (isProjectRole(role) && role !== member.role) change.mutate(role);
        }}
      >
        <SelectLabel className="sr-only">Role for {member.name}</SelectLabel>
        <SelectTrigger className="text-data">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {ROLE_ITEMS.map((item) => (
            <SelectItem key={item.value} value={item.value}>
              {item.label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      {failure ? (
        <FormAlert copy={failureCopy(failure, `Couldn't change the role of ${member.name}.`)} />
      ) : null}
    </div>
  );
}

const ADD_COPY: CopyByCode = {
  validation_failed: {
    title: "That person isn't in the organization anymore.",
    detail: "The list shows who is in it now. Choose someone else.",
  },
};

// Owners and admins of the organization are admins of every project already, so they are left out.
function addable(org: OrgMember[], listed: ProjectMember[]): OrgMember[] {
  const onProject = new Set(listed.map((member) => member.user_id));
  return org.filter(
    (person) =>
      person.role !== "owner" && person.role !== "admin" && !onProject.has(person.user_id),
  );
}

// Unmounts with the dialog, so it opens empty each time.
function AddMemberForm({
  project,
  listed,
  onAdded,
}: {
  project: SessionProject;
  listed: ProjectMember[];
  onAdded: () => void;
}) {
  const queryClient = useQueryClient();
  const org = useQuery({
    queryKey: ORG_MEMBERS_KEY,
    queryFn: ({ signal }) => listOrgMembers(signal),
  });
  const add = useMutation({
    mutationFn: ({ userId, role }: { userId: string; role: ProjectRole }) =>
      addProjectMember(project.id, { user_id: userId, role }),
    // The dialog closes once the list shows the new member.
    onSuccess: async () => {
      await queryClient.invalidateQueries({ queryKey: membersKey(project.id) });
      onAdded();
    },
    onError: (error) => {
      if (asUiError(error).code === "validation_failed") {
        void queryClient.invalidateQueries({ queryKey: ORG_MEMBERS_KEY });
      }
    },
  });
  const failure = add.isError ? asUiError(add.error) : null;
  const people = org.data ? addable(org.data.data, listed) : [];

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const role = form.get("role");
    add.mutate({
      userId: String(form.get("user_id")),
      role: isProjectRole(role) ? role : "member",
    });
  };

  return (
    <>
      <div className="flex flex-col gap-2">
        <DialogTitle>Add a member to {project.name}</DialogTitle>
        <DialogDescription>
          Choose someone in the organization and the role they get on this project.
        </DialogDescription>
      </div>
      <form
        className="flex min-h-0 flex-col gap-4"
        onSubmit={submit}
        onInput={() => {
          if (failure) add.reset();
        }}
      >
        <DialogBody>
          <PersonField org={org} people={people} />
          <Field>
            <FieldLabel>Role</FieldLabel>
            <Select name="role" items={ROLE_ITEMS} defaultValue="member" required>
              <SelectTrigger className="text-data">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {ROLE_ITEMS.map((item) => (
                  <SelectItem key={item.value} value={item.value}>
                    {item.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
        </DialogBody>
        {failure ? (
          <FormAlert copy={failureCopy(failure, "Couldn't add the member.", ADD_COPY)} />
        ) : null}
        <div className="flex justify-end gap-2">
          <DialogClose>Cancel</DialogClose>
          <Button
            type="submit"
            data-variant="solid"
            disabled={add.isPending || people.length === 0}
            focusableWhenDisabled
            aria-busy={add.isPending}
          >
            {add.isPending ? "Adding the member" : "Add member"}
          </Button>
        </div>
      </form>
    </>
  );
}

function PersonField({ org, people }: { org: UseQueryResult<OrgMemberList>; people: OrgMember[] }) {
  const search = useSearchParams();
  if (org.data === undefined && org.isError) {
    return (
      <FormAlert
        copy={failureCopy(asUiError(org.error), "Couldn't load the organization's members.")}
        action={
          <Button onClick={() => org.refetch()}>Retry the organization&apos;s members</Button>
        }
      />
    );
  }
  if (org.data !== undefined && people.length === 0) {
    return (
      <div className="flex flex-col gap-0.5 text-data">
        <p className="font-medium">
          Everyone in the organization is on this project already, or is an owner or admin of every
          project.
        </p>
        <p className="text-ink-soft">
          Invite someone in{" "}
          <Link href={scopedHref("/settings/members", search)}>Settings &gt; Members</Link>, then
          add them here.
        </p>
      </div>
    );
  }
  const items = people.map((person) => ({
    value: person.user_id,
    label: `${person.name} (${person.email})`,
  }));
  return (
    <Field>
      <FieldLabel>Person</FieldLabel>
      <Select
        name="user_id"
        items={items}
        required
        disabled={org.data === undefined}
        placeholder={
          org.data === undefined ? "Loading the organization's members" : "Choose someone"
        }
      >
        <SelectTrigger className="text-data">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {people.map((person) => (
            <SelectItem key={person.user_id} value={person.user_id}>
              <span className="flex flex-col">
                <span>{person.name}</span>
                <span className="text-label text-ink-soft">{person.email}</span>
              </span>
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <FieldDescription>
        People in the organization who aren&apos;t on this project. Owners and admins are admins of
        every project, so they aren&apos;t listed.
      </FieldDescription>
      <FieldError match="valueMissing">Choose who to add.</FieldError>
    </Field>
  );
}
