import { act, renderHook } from "@testing-library/react";
import { beforeEach, describe, expect, it } from "vitest";
import { useSessionOrganizer } from "@/hooks/useSessionOrganizer";

const STORAGE_KEY = "ai-coding-session-organizer";
const key = "codex:session-1:/original/session.jsonl";

describe("useSessionOrganizer", () => {
  beforeEach(() => localStorage.removeItem(STORAGE_KEY));

  it("keeps archive and pin independent across remounts", () => {
    const first = renderHook(useSessionOrganizer);
    act(() => first.result.current.togglePin(key));
    act(() => first.result.current.toggleArchive(key));
    expect(first.result.current.pinnedKeys.has(key)).toBe(true);
    expect(first.result.current.archivedKeys.has(key)).toBe(true);
    first.unmount();
    const second = renderHook(useSessionOrganizer);
    expect(second.result.current.pinnedKeys.has(key)).toBe(true);
    expect(second.result.current.archivedKeys.has(key)).toBe(true);
    act(() => second.result.current.togglePin(key));
    expect(second.result.current.pinnedKeys.has(key)).toBe(false);
    expect(second.result.current.archivedKeys.has(key)).toBe(true);
    act(() => second.result.current.togglePin(key));
    act(() => second.result.current.toggleArchive(key));
    expect(second.result.current.pinnedKeys.has(key)).toBe(true);
    expect(second.result.current.archivedKeys.has(key)).toBe(false);
  });

  it("loads legacy state and persists trimmed custom names without changing pin or archive", () => {
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({ pinned: [key], archived: [key] }),
    );
    const first = renderHook(useSessionOrganizer);
    expect(first.result.current.names).toEqual({});
    act(() => {
      expect(first.result.current.rename(key, "  客户项目复盘  ")).toBe(true);
    });
    first.unmount();
    const second = renderHook(useSessionOrganizer);
    expect(second.result.current.names[key]).toBe("客户项目复盘");
    expect(second.result.current.pinnedKeys.has(key)).toBe(true);
    expect(second.result.current.archivedKeys.has(key)).toBe(true);
    act(() => {
      expect(second.result.current.rename(key, "  ")).toBe(true);
    });
    expect(second.result.current.names[key]).toBeUndefined();
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!).names).toEqual({});
  });

  it("validates trimmed names at 120 characters and keeps the previous name when rejected", () => {
    const { result } = renderHook(useSessionOrganizer);
    const maxName = "名".repeat(120);
    act(() => {
      expect(result.current.rename(key, ` ${maxName} `)).toBe(true);
    });
    act(() => {
      expect(result.current.rename(key, `${maxName}多`)).toBe(false);
    });
    expect(result.current.names[key]).toBe(maxName);
    expect(JSON.parse(localStorage.getItem(STORAGE_KEY)!).names[key]).toBe(
      maxName,
    );
  });

  it("removes only explicitly deleted keys and preserves unseen sessions", () => {
    const unseen = "claude:other:/temporarily-unavailable/session.jsonl";
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({
        pinned: [key, unseen],
        archived: [key, unseen],
        names: { [key]: "删除目标", [unseen]: "保留目标" },
      }),
    );
    const { result } = renderHook(useSessionOrganizer);
    act(() => result.current.removeSessions(new Set([key])));
    expect([...result.current.pinnedKeys]).toEqual([unseen]);
    expect([...result.current.archivedKeys]).toEqual([unseen]);
    expect(result.current.names).toEqual({ [unseen]: "保留目标" });
  });

  it("ignores malformed stored entries without losing valid local names", () => {
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({
        pinned: [key, 2],
        archived: null,
        names: {
          [key]: "  正常名称  ",
          invalid: 42,
          blank: "  ",
          tooLong: "名".repeat(121),
        },
      }),
    );
    const { result } = renderHook(useSessionOrganizer);
    expect([...result.current.pinnedKeys]).toEqual([key]);
    expect([...result.current.archivedKeys]).toEqual([]);
    expect(result.current.names).toEqual({ [key]: "正常名称" });
    expect(result.current.folders).toEqual([]);
    expect(result.current.folderAssignments).toEqual({});
  });

  it("supports creating, renaming, collapsing, assigning, and deleting project folders without deleting sessions", () => {
    const secondKey = "gemini:agy-2:/brain/agy-2/transcript.jsonl";
    const first = renderHook(useSessionOrganizer);

    let folderId = "";
    act(() => {
      const created = first.result.current.createFolder("  财务对账  ");
      expect(created?.name).toBe("财务对账");
      folderId = created!.id;
    });

    act(() => {
      first.result.current.assignSessionsToFolder([key, secondKey], folderId);
      first.result.current.toggleFolderCollapsed(folderId);
    });

    expect(first.result.current.pinnedKeys.has(key)).toBe(true);
    expect(first.result.current.pinnedKeys.has(secondKey)).toBe(true);
    expect(first.result.current.folderAssignments[key]).toBe(folderId);
    expect(first.result.current.folderAssignments[secondKey]).toBe(folderId);
    expect(first.result.current.collapsedFolderIds.has(folderId)).toBe(true);

    first.unmount();
    const second = renderHook(useSessionOrganizer);
    expect(second.result.current.folders).toEqual([
      { id: folderId, name: "财务对账" },
    ]);
    expect(second.result.current.collapsedFolderIds.has(folderId)).toBe(true);

    act(() => {
      expect(second.result.current.renameFolder(folderId, "财务项目组")).toBe(
        true,
      );
    });
    expect(second.result.current.folders[0].name).toBe("财务项目组");

    // Unpinning a session removes its folder assignment
    act(() => second.result.current.togglePin(secondKey));
    expect(second.result.current.pinnedKeys.has(secondKey)).toBe(false);
    expect(second.result.current.folderAssignments[secondKey]).toBeUndefined();

    // Deleting a folder preserves pinned sessions
    act(() => second.result.current.deleteFolder(folderId));
    expect(second.result.current.folders).toEqual([]);
    expect(second.result.current.folderAssignments).toEqual({});
    expect(second.result.current.pinnedKeys.has(key)).toBe(true);
  });

  it("isolates project folders strictly by providerId and infers legacy folder provider on load", () => {
    const claudeKey = "claude:c-1:/claude/session.jsonl";
    const codexKey = "codex:x-1:/codex/session.jsonl";
    const agyKey = "gemini:g-1:/agy/session.jsonl";

    const first = renderHook(useSessionOrganizer);
    let claudeFolderId = "";
    let agyFolderId = "";
    act(() => {
      claudeFolderId = first.result.current.createFolder("Claude 专属", "claude")!.id;
      agyFolderId = first.result.current.createFolder("AGY 专属", "gemini")!.id;
    });

    // Cross-provider assignment must be rejected; same-provider assignment succeeds
    act(() => {
      first.result.current.assignSessionsToFolder([claudeKey, codexKey, agyKey], claudeFolderId);
      first.result.current.assignSessionsToFolder([agyKey, claudeKey], agyFolderId);
    });

    expect(first.result.current.folderAssignments[claudeKey]).toBe(claudeFolderId);
    expect(first.result.current.folderAssignments[codexKey]).toBeUndefined();
    expect(first.result.current.folderAssignments[agyKey]).toBe(agyFolderId);

    first.unmount();
    const reloaded = renderHook(useSessionOrganizer);
    expect(reloaded.result.current.folders).toEqual([
      { id: claudeFolderId, name: "Claude 专属", providerId: "claude" },
      { id: agyFolderId, name: "AGY 专属", providerId: "gemini" },
    ]);
    reloaded.unmount();

    // Legacy untagged folder with single-provider sessions auto-infers providerId
    localStorage.setItem(
      STORAGE_KEY,
      JSON.stringify({
        pinned: [codexKey],
        archived: [],
        names: {},
        folders: [{ id: "legacy-1", name: "旧 Codex 项目" }],
        folderAssignments: { [codexKey]: "legacy-1" },
      }),
    );
    const migrated = renderHook(useSessionOrganizer);
    expect(migrated.result.current.folders).toEqual([
      { id: "legacy-1", name: "旧 Codex 项目", providerId: "codex" },
    ]);
  });
});
