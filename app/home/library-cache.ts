import type { ApiLibraryEntry } from "../lib/media";
import type { LibraryCache, SortDirection, SortField } from "./types";

export const LIBRARY_CACHE_DB = "tms-client-cache";
export const LIBRARY_CACHE_STORE = "library-cache-v13";
// IndexedDB only runs onupgradeneeded when this version increases. Bump it
// whenever the library cache moves to a new object store.
export const LIBRARY_CACHE_DB_VERSION = 2;
export const LEGACY_LIBRARY_CACHE_KEY = "framebox:library-cache:v6";
export const libraryCachePageKey = (folder: string | null, sort: SortField, direction: SortDirection) => `${folder ?? "root"}\u0000${sort}\u0000${direction}`;
export const cachedFolderFromRoot = (cache: LibraryCache, folder: string | null): ApiLibraryEntry[] | null => {
  if (!cache.entries.length) return null;
  if (!folder) return cache.entries;
  const prefix = `${folder}/`;
  const children = cache.entries.filter((entry) => entry.path.startsWith(prefix) && !entry.path.slice(prefix.length).includes("/"));
  // Root scans do not follow external library junctions, so an absent folder
  // must still be loaded from the server rather than shown as an empty hit.
  return children.length ? children : null;
};
export let libraryCacheDbPromise: Promise<IDBDatabase> | null = null;
export const openLibraryCacheDb = () => {
  if (libraryCacheDbPromise) return libraryCacheDbPromise;
  libraryCacheDbPromise = new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open(LIBRARY_CACHE_DB, LIBRARY_CACHE_DB_VERSION);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(LIBRARY_CACHE_STORE)) {
        request.result.createObjectStore(LIBRARY_CACHE_STORE);
      }
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
  return libraryCacheDbPromise;
};
export let activeCacheReadPromise: Promise<LibraryCache | null> | null = null;
export const readLibraryCache = async (userId: number | undefined): Promise<LibraryCache | null> => {
  if (userId === undefined) return null;
  if (activeCacheReadPromise) return activeCacheReadPromise;

  activeCacheReadPromise = (async () => {
    try {
      const database = await openLibraryCacheDb();
      const parsed = await new Promise<LibraryCache | null>((resolve, reject) => {
        const request = database.transaction(LIBRARY_CACHE_STORE, "readonly").objectStore(LIBRARY_CACHE_STORE).get(userId);
        request.onsuccess = () => resolve((request.result as LibraryCache | undefined) ?? null);
        request.onerror = () => reject(request.error);
      });
      if (!parsed) {
        console.log(`[Cache DB] readLibraryCache found no record for user ${userId}`);
        return null;
      }
      const isValid = parsed.version === 13 && parsed.userId === userId && Array.isArray(parsed.entries) && Array.isArray(parsed.favoritePaths) && parsed.pages && parsed.userState;
      if (!isValid) {
        console.warn(`[Cache DB] readLibraryCache found INVALID record for user ${userId}. version=${parsed.version}, expected 13. keys=${Object.keys(parsed)}`);
        return null;
      }
      console.log(`[Cache DB] Successfully read cache for user ${userId}. pages keys: ${Object.keys(parsed.pages).length}`);
      return parsed;
    } catch (err) {
      console.error(`[Cache DB] Failed to read cache for user ${userId}:`, err);
      return null;
    } finally {
      activeCacheReadPromise = null;
    }
  })();

  return activeCacheReadPromise;
};
export let writeLibraryCacheTimeout: ReturnType<typeof setTimeout> | null = null;
export const writeLibraryCache = (cache: LibraryCache, immediate = false) => {
  if (writeLibraryCacheTimeout) clearTimeout(writeLibraryCacheTimeout);
  const persist = async () => {
    try {
      const database = await openLibraryCacheDb();
      await new Promise<void>((resolve, reject) => {
        const transaction = database.transaction(LIBRARY_CACHE_STORE, "readwrite");
        transaction.objectStore(LIBRARY_CACHE_STORE).put(cache, cache.userId);
        transaction.oncomplete = () => {
          console.log(`[Cache DB] Successfully wrote cache to IndexedDB for user ${cache.userId}`);
          resolve();
        };
        transaction.onerror = () => {
          console.error(`[Cache DB] Error writing cache to IndexedDB:`, transaction.error);
          reject(transaction.error);
        };
        transaction.onabort = () => {
          console.error(`[Cache DB] Aborted writing cache to IndexedDB:`, transaction.error);
          reject(transaction.error);
        };
      });
      localStorage.removeItem(LEGACY_LIBRARY_CACHE_KEY);
    } catch (err) {
      console.error(`[Cache DB] Failed to write cache to IndexedDB:`, err);
    }
  };
  // A folder click navigates to a new document. Persist server pages before
  // that navigation can discard a delayed write; debounce metadata updates.
  if (immediate) return persist();
  writeLibraryCacheTimeout = setTimeout(() => { void persist(); }, 1000);
};
