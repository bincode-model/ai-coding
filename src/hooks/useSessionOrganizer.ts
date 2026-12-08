import { useCallback, useMemo, useState } from "react";

const STORAGE_KEY = "ai-coding-session-organizer";

export interface SessionFolder {
  id: string;
  name: string;
  providerId?: string;
}

interface OrganizerState {
  pinned: string[];
  archived: string[];
  names: Record<string, string>;
  folders: SessionFolder[];
  folderAssignments: Record<string, string>;
  collapsedFolders: string[];
}

export const SESSION_NAME_MAX_LENGTH = 120;
export const SESSION_FOLDER_NAME_MAX_LENGTH = 60;

const emptyState = (): OrganizerState => ({
  pinned: [],
  archived: [],
  names: {},
  folders: [],
  folderAssignments: {},
  collapsedFolders: [],
});

const sanitizeNames = (value: unknown): Record<string, string> =>
  value && typeof value === "object" && !Array.isArray(value)
    ? Object.fromEntries(
        Object.entries(value)
          .filter(
            ([, name]) =>
              typeof name === "string" &&
              name.trim().length > 0 &&
              name.trim().length <= SESSION_NAME_MAX_LENGTH,
          )
          .map(([key, name]) => [key, (name as string).trim()]),
      )
    : {};

const sanitizeKeys = (value: unknown): string[] =>
  Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string")
    : [];

const extractKeyProvider = (key: string): string | undefined => {
  const idx = key.indexOf(":");
  if (idx <= 0) return undefined;
  const provider = key.slice(0, idx).trim();
  return provider || undefined;
};

const sanitizeFolders = (value: unknown): SessionFolder[] => {
  if (!Array.isArray(value)) return [];
  const seen = new Set<string>();
  const result: SessionFolder[] = [];
  for (const item of value) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const rawId = (item as { id?: unknown }).id;
    const rawName = (item as { name?: unknown }).name;
    const rawProviderId = (item as { providerId?: unknown }).providerId;
    if (typeof rawId !== "string" || typeof rawName !== "string") continue;
    const id = rawId.trim();
    const name = rawName.trim();
    if (!id || seen.has(id)) continue;
    if (!name || name.length > SESSION_FOLDER_NAME_MAX_LENGTH) continue;
    const providerId =
      typeof rawProviderId === "string" && rawProviderId.trim()
        ? rawProviderId.trim()
        : undefined;
    seen.add(id);
    result.push(providerId ? { id, name, providerId } : { id, name });
  }
  return result;
};

const sanitizeFolderAssignments = (
  value: unknown,
  validFolderIds: Set<string>,
): Record<string, string> =>
  value && typeof value === "object" && !Array.isArray(value)
    ? Object.fromEntries(
        Object.entries(value).filter(
          ([, folderId]) =>
            typeof folderId === "string" && validFolderIds.has(folderId),
        ),
      )
    : {};

const createFolderId = (): string => {
  if (
    typeof crypto !== "undefined" &&
    typeof crypto.randomUUID === "function"
  ) {
    return `folder-${crypto.randomUUID()}`;
  }
  return `folder-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
};

const readState = (): OrganizerState => {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return emptyState();
    const parsed = JSON.parse(raw) as Partial<OrganizerState>;
    const rawFolders = sanitizeFolders(parsed.folders);
    const validFolderIds = new Set(rawFolders.map((folder) => folder.id));
    const folderAssignments = sanitizeFolderAssignments(
      parsed.folderAssignments,
      validFolderIds,
    );
    // Infer providerId for legacy untagged folders when all assigned sessions belong to one provider
    const providersByFolder = new Map<string, Set<string>>();
    for (const [sessionKey, folderId] of Object.entries(folderAssignments)) {
      const p = extractKeyProvider(sessionKey);
      if (!p) continue;
      const set = providersByFolder.get(folderId) ?? new Set<string>();
      set.add(p);
      providersByFolder.set(folderId, set);
    }
    const folders = rawFolders.map((folder) => {
      if (folder.providerId) return folder;
      const inferred = providersByFolder.get(folder.id);
      if (inferred && inferred.size === 1) {
        const [onlyProvider] = Array.from(inferred);
        return { ...folder, providerId: onlyProvider };
      }
      return folder;
    });
    const collapsedFolders = sanitizeKeys(parsed.collapsedFolders).filter(
      (id) => validFolderIds.has(id),
    );
    return {
      pinned: sanitizeKeys(parsed.pinned),
      archived: sanitizeKeys(parsed.archived),
      names: sanitizeNames(parsed.names),
      folders,
      folderAssignments,
      collapsedFolders,
    };
  } catch {
    return emptyState();
  }
};

const writeState = (state: OrganizerState) => {
  try {
    const payload: Partial<OrganizerState> = {
      pinned: state.pinned,
      archived: state.archived,
      names: state.names,
    };
    if (state.folders.length > 0) payload.folders = state.folders;
    if (Object.keys(state.folderAssignments).length > 0) {
      payload.folderAssignments = state.folderAssignments;
    }
    if (state.collapsedFolders.length > 0) {
      payload.collapsedFolders = state.collapsedFolders;
    }
    localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch {
    // localStorage 不可用时静默降级为仅内存状态
  }
};

/**
 * 会话置顶、归档、文件夹分组与本地名称互相独立，不改写原始会话文件。
 * 状态持久化在 localStorage，key 为会话的 getSessionKey 结果。
 */
export function useSessionOrganizer() {
  const [state, setState] = useState<OrganizerState>(readState);

  const pinnedKeys = useMemo(() => new Set(state.pinned), [state.pinned]);
  const archivedKeys = useMemo(() => new Set(state.archived), [state.archived]);
  const collapsedFolderIds = useMemo(
    () => new Set(state.collapsedFolders),
    [state.collapsedFolders],
  );

  const pinnedOrder = useCallback(
    (key: string) => state.pinned.indexOf(key),
    [state.pinned],
  );

  const update = useCallback(
    (updater: (current: OrganizerState) => OrganizerState) => {
      setState((current) => {
        const next = updater(current);
        if (next === current) return current;
        writeState(next);
        return next;
      });
    },
    [],
  );

  const togglePin = useCallback(
    (key: string) => {
      update((current) => {
        if (current.pinned.includes(key)) {
          const folderAssignments = { ...current.folderAssignments };
          delete folderAssignments[key];
          return {
            ...current,
            pinned: current.pinned.filter((k) => k !== key),
            folderAssignments,
          };
        }
        return { ...current, pinned: [...current.pinned, key] };
      });
    },
    [update],
  );

  const toggleArchive = useCallback(
    (key: string) => {
      update((current) =>
        current.archived.includes(key)
          ? { ...current, archived: current.archived.filter((k) => k !== key) }
          : {
              ...current,
              archived: [...current.archived, key],
            },
      );
    },
    [update],
  );

  const rename = useCallback(
    (key: string, value: string) => {
      const name = value.trim();
      if (name.length > SESSION_NAME_MAX_LENGTH) return false;
      update((current) => {
        const names = { ...current.names };
        if (name) names[key] = name;
        else delete names[key];
        return { ...current, names };
      });
      return true;
    },
    [update],
  );

  const createFolder = useCallback(
    (value: string, providerId?: string): SessionFolder | null => {
      const name = value.trim();
      if (!name || name.length > SESSION_FOLDER_NAME_MAX_LENGTH) return null;
      const cleanProvider =
        typeof providerId === "string" && providerId.trim()
          ? providerId.trim()
          : undefined;
      const folder: SessionFolder = cleanProvider
        ? { id: createFolderId(), name, providerId: cleanProvider }
        : { id: createFolderId(), name };
      update((current) => ({
        ...current,
        folders: [...current.folders, folder],
      }));
      return folder;
    },
    [update],
  );

  const renameFolder = useCallback(
    (folderId: string, value: string): boolean => {
      const name = value.trim();
      if (!name || name.length > SESSION_FOLDER_NAME_MAX_LENGTH) return false;
      let updated = false;
      update((current) => {
        if (!current.folders.some((folder) => folder.id === folderId)) {
          return current;
        }
        updated = true;
        return {
          ...current,
          folders: current.folders.map((folder) =>
            folder.id === folderId ? { ...folder, name } : folder,
          ),
        };
      });
      return updated;
    },
    [update],
  );

  // 删除文件夹仅解散分组，绝不删除会话或取消置顶
  const deleteFolder = useCallback(
    (folderId: string) => {
      update((current) => {
        if (!current.folders.some((folder) => folder.id === folderId)) {
          return current;
        }
        const folderAssignments = Object.fromEntries(
          Object.entries(current.folderAssignments).filter(
            ([, assignedId]) => assignedId !== folderId,
          ),
        );
        return {
          ...current,
          folders: current.folders.filter((folder) => folder.id !== folderId),
          folderAssignments,
          collapsedFolders: current.collapsedFolders.filter(
            (id) => id !== folderId,
          ),
        };
      });
    },
    [update],
  );

  const assignSessionsToFolder = useCallback(
    (keys: string[], folderId: string | null) => {
      if (keys.length === 0) return;
      update((current) => {
        const targetFolder =
          folderId === null
            ? null
            : current.folders.find((folder) => folder.id === folderId) ?? null;
        if (folderId !== null && !targetFolder) {
          return current;
        }
        const folderAssignments = { ...current.folderAssignments };
        const pinnedSet = new Set(current.pinned);
        const nextPinned = [...current.pinned];
        let changed = false;
        for (const key of keys) {
          if (folderId === null) {
            if (key in folderAssignments) {
              delete folderAssignments[key];
              changed = true;
            }
          } else {
            const keyProvider = extractKeyProvider(key);
            if (
              targetFolder?.providerId &&
              keyProvider &&
              keyProvider !== targetFolder.providerId
            ) {
              continue;
            }
            if (folderAssignments[key] !== folderId) {
              folderAssignments[key] = folderId;
              changed = true;
            }
            if (!pinnedSet.has(key)) {
              pinnedSet.add(key);
              nextPinned.push(key);
              changed = true;
            }
          }
        }
        if (!changed) return current;
        return {
          ...current,
          pinned: nextPinned,
          folderAssignments,
        };
      });
    },
    [update],
  );

  const toggleFolderCollapsed = useCallback(
    (folderId: string) => {
      update((current) => {
        if (!current.folders.some((folder) => folder.id === folderId)) {
          return current;
        }
        const collapsedFolders = current.collapsedFolders.includes(folderId)
          ? current.collapsedFolders.filter((id) => id !== folderId)
          : [...current.collapsedFolders, folderId];
        return {
          ...current,
          collapsedFolders,
        };
      });
    },
    [update],
  );

  // 仅明确删除成功才清理；扫描暂缺、切换 Agent 不代表会话已删除。
  const removeSessions = useCallback(
    (deletedKeys: Set<string>) => {
      update((current) => {
        const pinned = current.pinned.filter((key) => !deletedKeys.has(key));
        const archived = current.archived.filter(
          (key) => !deletedKeys.has(key),
        );
        const names = Object.fromEntries(
          Object.entries(current.names).filter(
            ([key]) => !deletedKeys.has(key),
          ),
        );
        const folderAssignments = Object.fromEntries(
          Object.entries(current.folderAssignments).filter(
            ([key]) => !deletedKeys.has(key),
          ),
        );
        if (
          pinned.length === current.pinned.length &&
          archived.length === current.archived.length &&
          Object.keys(names).length === Object.keys(current.names).length &&
          Object.keys(folderAssignments).length ===
            Object.keys(current.folderAssignments).length
        ) {
          return current;
        }
        return {
          ...current,
          pinned,
          archived,
          names,
          folderAssignments,
        };
      });
    },
    [update],
  );

  return {
    pinnedKeys,
    archivedKeys,
    pinnedOrder,
    togglePin,
    toggleArchive,
    names: state.names,
    rename,
    folders: state.folders,
    folderAssignments: state.folderAssignments,
    collapsedFolderIds,
    createFolder,
    renameFolder,
    deleteFolder,
    assignSessionsToFolder,
    toggleFolderCollapsed,
    removeSessions,
  };
}
