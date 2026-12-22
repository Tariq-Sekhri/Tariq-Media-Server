import type { AdminUser } from "./types";

export const ADMIN_USERS_CACHE_TTL_MS = 60_000;
export const adminUsersCacheKey = (userId: number) => `tms:admin-users:${userId}`;
export const readCachedAdminUsers = (userId: number | undefined): AdminUser[] => {
  if (typeof window === "undefined" || !userId) return [];
  try {
    const cached = JSON.parse(sessionStorage.getItem(adminUsersCacheKey(userId)) ?? "null") as { savedAt?: number; users?: AdminUser[] } | null;
    return cached && Date.now() - (cached.savedAt ?? 0) < ADMIN_USERS_CACHE_TTL_MS && Array.isArray(cached.users) ? cached.users : [];
  } catch { return []; }
};
export const cacheAdminUsers = (userId: number | undefined, users: AdminUser[]) => {
  if (typeof window === "undefined" || !userId) return;
  try { sessionStorage.setItem(adminUsersCacheKey(userId), JSON.stringify({ savedAt: Date.now(), users })); } catch { /* Private browsing or a full session store should not block administration. */ }
};
