// Records returned by the TMS server that more than one screen uses.

export type LibraryContentType = "mixed" | "movies_tv" | "music" | "files";
export type LibraryMember = { name: string; can_view: boolean; can_delete: boolean; can_move: boolean; can_create_folders: boolean; can_upload: boolean; can_download: boolean; can_rename: boolean };
export type LibraryConfig = { content_type: LibraryContentType; members: LibraryMember[]; title_folders: string[]; trickplay_enabled?: boolean; folder_structure_static: boolean };
export type DeviceSession = { token: string; created_at: number; device: string; user_agent: string; ip_address: string; current: boolean; expires_at: number };
export type TrashEntry = { id: string; original_path: string; stored_name: string; name: string; kind: "file" | "folder"; size: number; deleted_at: number };
export type Playlist = { id: string; name: string; paths: string[]; created_at: number; updated_at?: number };
export type TagDefinition = { name: string; created_at: number; updated_at?: number };
export type TrailerMetadata = { source?: string; type?: string; name?: string };
