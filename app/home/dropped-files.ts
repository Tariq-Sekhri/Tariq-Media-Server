import type { UploadCandidate, WebkitDirectoryEntry, WebkitEntry, WebkitFileEntry } from "./types";

export const readDirectoryEntries = async (reader: ReturnType<WebkitDirectoryEntry["createReader"]>) => {
  const entries: WebkitEntry[] = [];
  while (true) {
    const batch = await new Promise<WebkitEntry[]>((resolve) => reader.readEntries(resolve, () => resolve([])));
    if (!batch.length) return entries;
    entries.push(...batch);
  }
};
export const collectDroppedEntryFiles = async (entry: WebkitEntry): Promise<UploadCandidate[]> => {
  if (entry.isFile) {
    return new Promise((resolve) => (entry as WebkitFileEntry).file(
      (file) => resolve([{ file, relativePath: entry.fullPath.replace(/^\/+/, "") || file.name }]),
      () => resolve([]),
    ));
  }
  if (!entry.isDirectory) return [];
  const entries = await readDirectoryEntries((entry as WebkitDirectoryEntry).createReader());
  return (await Promise.all(entries.map(collectDroppedEntryFiles))).flat();
};
export const collectDroppedUploadFiles = async (dataTransfer: DataTransfer): Promise<UploadCandidate[]> => {
  const entries = Array.from(dataTransfer.items)
    .map((item) => (item as DataTransferItem & { webkitGetAsEntry?: () => WebkitEntry | null }).webkitGetAsEntry?.())
    .filter((entry): entry is WebkitEntry => entry !== null && entry !== undefined);
  if (!entries.length) return Array.from(dataTransfer.files).map((file) => ({ file }));
  return (await Promise.all(entries.map(collectDroppedEntryFiles))).flat();
};
