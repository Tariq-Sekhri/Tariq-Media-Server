import { emptyAdminPermissions, type AdminPermissions } from "../lib/auth";
import type { LibraryContentType, LibraryMember } from "../lib/types";

export const libraryTypes: { value: LibraryContentType; label: string }[] = [
  { value: "mixed", label: "Mixed media" },
  { value: "movies_tv", label: "Movies & TV shows" },
  { value: "music", label: "Music" },
  { value: "files", label: "Any files" },
];
export const libraryMemberPreset = (member: LibraryMember | undefined): "none" | "viewer" | "user" | "editor" | "manager" => {
  if (!member?.can_view) return "none";
  if (member.can_delete) return "manager";
  if (member.can_upload && member.can_download && !member.can_move && !member.can_create_folders && !member.can_rename) return "user";
  if (member.can_move || member.can_create_folders || member.can_upload || member.can_download || member.can_rename) return "editor";
  return "viewer";
};
export const libraryPresetLabel = (preset: ReturnType<typeof libraryMemberPreset>) => ({ none: "No access", viewer: "Viewer", user: "User", editor: "Editor", manager: "Manager" })[preset];
export const libraryPermissions: { key: keyof Omit<LibraryMember, "name">; label: string; description: string }[] = [
  { key: "can_view", label: "View media", description: "Browse and play" },
  { key: "can_delete", label: "Delete", description: "Remove files" },
  { key: "can_move", label: "Move", description: "Organize files" },
  { key: "can_create_folders", label: "Create folders", description: "Add folders" },
  { key: "can_upload", label: "Upload files", description: "Add files from a computer" },
  { key: "can_download", label: "Server downloads", description: "Add yt-dlp and magnet downloads" },
  { key: "can_rename", label: "Rename", description: "Change names" },
];
export const accountPermissions: { key: keyof AdminPermissions; label: string; description: string }[] = [
  { key: "access_admin_panel", label: "Access admin panel", description: "Open the dashboard and its permitted sections" },
  { key: "view_users", label: "View users", description: "See accounts, password status, and storage usage" },
  { key: "create_users", label: "Create users", description: "Add standard user accounts" },
  { key: "edit_users", label: "Edit users", description: "Change passwords, quotas, and standard accounts" },
  { key: "delete_users", label: "Delete users", description: "Remove standard accounts and revoke their sessions" },
  { key: "view_logs", label: "View metrics", description: "See client performance and load-time metrics" },
  { key: "view_processes", label: "View running work", description: "See active downloads, FFmpeg work, and server jobs across users" },
  { key: "manage_libraries", label: "Manage libraries", description: "Create, configure, and remove libraries" },
  { key: "manage_downloads", label: "Manage yt-dlp", description: "Manage yt-dlp and download pacing" },
  { key: "logout_other_users", label: "Log out other users", description: "View and revoke remembered devices for non-admin accounts" },
  { key: "logout_admins", label: "Log out administrators", description: "View and revoke devices for any account, including administrators" },
];
export const accountPreset = (preset: "users" | "auditor" | "libraries") => ({
  ...emptyAdminPermissions(),
  access_admin_panel: true,
  ...(preset === "users" ? { view_users: true, create_users: true, edit_users: true, delete_users: true } : {}),
  ...(preset === "auditor" ? { view_logs: true } : {}),
  ...(preset === "libraries" ? { manage_libraries: true } : {}),
});
