import type { CatalogFilter, LibraryBrowsePreferenceStore, LibraryBrowsePreferences, SortField } from "./types";

export const parseCatalogFilter = (value: string | null): CatalogFilter => value === "movies" ? "movie" : value === "shows" ? "series" : "all";
export const FAVORITES_FILTER = "Favorites";
export const LIBRARY_BROWSE_PREFS_KEY = "tms_library_browse_prefs";
export const DEFAULT_LIBRARY_BROWSE_PREFS: LibraryBrowsePreferences = { sort: "opened", sortDirection: "desc", tag: "All", view: "grid" };
export const validSortField = (value: string | null | undefined): SortField | null =>
  value === "name" || value === "size" || value === "length" || value === "type" || value === "date" || value === "opened" ? value : null;
export const normalizeLibraryBrowsePrefs = (prefs: Partial<LibraryBrowsePreferences> | null | undefined): LibraryBrowsePreferences => ({
  sort: validSortField(prefs?.sort) ?? DEFAULT_LIBRARY_BROWSE_PREFS.sort,
  sortDirection: prefs?.sortDirection === "asc" ? "asc" : "desc",
  tag: typeof prefs?.tag === "string" && prefs.tag ? prefs.tag : DEFAULT_LIBRARY_BROWSE_PREFS.tag,
  view: prefs?.view === "list" ? "list" : "grid",
});
export const normalizeActiveTags = (values: string[]): string[] => {
  const raw = values.length > 1 ? values : (() => {
    const value = values[0] ?? "";
    try {
      const parsed = JSON.parse(value);
      return Array.isArray(parsed) ? parsed : [value];
    } catch {
      return [value];
    }
  })();
  return [...new Set(raw.filter((value): value is string => typeof value === "string" && value && value !== "All"))].slice(-1);
};
export const readLibraryBrowsePreferenceStore = (): LibraryBrowsePreferenceStore => {
  if (typeof window === "undefined") return { version: 3, root: DEFAULT_LIBRARY_BROWSE_PREFS, folders: {} };
  try {
    const parsed = JSON.parse(window.localStorage.getItem(LIBRARY_BROWSE_PREFS_KEY) ?? "null") as Partial<LibraryBrowsePreferenceStore & LibraryBrowsePreferences> | null;
    if (parsed?.version === 3) return { version: 3, root: normalizeLibraryBrowsePrefs(parsed.root), folders: parsed.folders ?? {} };
    // Keep the previous global view as the root default, then remember each
    // library and folder independently from this point onward.
    const legacyView = window.localStorage.getItem("tms_library_view") === "list" ? "list" : "grid";
    if (parsed?.version === 2) return { version: 3, root: { ...normalizeLibraryBrowsePrefs(parsed.root), view: legacyView }, folders: parsed.folders ?? {} };
    return { version: 3, root: { ...normalizeLibraryBrowsePrefs(parsed), view: legacyView }, folders: {} };
  } catch {
    return { version: 3, root: DEFAULT_LIBRARY_BROWSE_PREFS, folders: {} };
  }
};
export const SEASON_FOLDER = /^(season|series|s)\s*\d+$|^specials$/i;
export const readLibraryBrowsePrefs = (folder?: string | null): LibraryBrowsePreferences => {
  const store = readLibraryBrowsePreferenceStore();
  // Do not leak a root filter into a folder that has never saved one.
  if (!folder) return store.root;
  const saved = store.folders[folder];
  // Seasons list episodes in order until the user picks another sort.
  if (!saved?.sort && SEASON_FOLDER.test(folder.split("/").pop() ?? "")) return normalizeLibraryBrowsePrefs({ ...saved, sort: "name", sortDirection: "asc" });
  return normalizeLibraryBrowsePrefs(saved);
};
export const writeLibraryBrowsePrefs = (prefs: Partial<LibraryBrowsePreferences>, folder?: string | null) => {
  if (typeof window === "undefined") return;
  try {
    const store = readLibraryBrowsePreferenceStore();
    if (folder) store.folders[folder] = { ...readLibraryBrowsePrefs(folder), ...prefs };
    else store.root = { ...store.root, ...prefs };
    window.localStorage.setItem(LIBRARY_BROWSE_PREFS_KEY, JSON.stringify(store));
  } catch {}
};
