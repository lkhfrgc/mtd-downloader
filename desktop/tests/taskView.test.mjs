import assert from "node:assert/strict";
import test from "node:test";
import {
  ALL_GROUP_FILTER,
  buildProgressSlices,
  categoryCounts,
  categoryGroupId,
  groupTasksByCategory,
  manualReorderEnabled,
  taskMatchesGroup,
  taskMatchesSearch,
  taskTimestamp,
} from "../src/taskView.ts";

const categories = [
  { id: "video", name: "视频", directory: "D:\\Downloads\\视频", extensions: ["mp4"] },
  { id: "document", name: "文档", directory: "D:\\Downloads\\文档", extensions: ["pdf"] },
];

const task = (id, overrides = {}) => ({
  id,
  name: `${id}.bin`,
  url: `https://example.test/${id}`,
  directory: "D:\\Downloads",
  status: "queued",
  bytes: 0,
  speedBps: 0,
  connections: 8,
  activeConnections: 0,
  adaptive: false,
  limitRate: 0,
  overwrite: false,
  conflict: "rename",
  hasHeaders: false,
  createdAt: "2026-12-23T08:00:00Z",
  updatedAt: "2026-12-23T09:00:00Z",
  queueId: "default",
  position: 0,
  autoCategory: true,
  attempts: 0,
  ...overrides,
});

test("groups tasks in category order and keeps uncategorized tasks last", () => {
  const tasks = [
    task("video-a", { categoryId: "video" }),
    task("document-a", { categoryId: "document" }),
    task("plain", { categoryId: null }),
    task("video-b", { categoryId: "video" }),
    task("deleted-category", { categoryId: "removed" }),
  ];

  const groups = groupTasksByCategory(tasks, categories);

  assert.deepEqual(
    groups.map((group) => [group.id, group.name, group.tasks.map((item) => item.id)]),
    [
      [categoryGroupId("video"), "视频", ["video-a", "video-b"]],
      [categoryGroupId("document"), "文档", ["document-a"]],
      ["uncategorized", "未分类", ["plain", "deleted-category"]],
    ],
  );
});

test("omits empty groups and returns no groups for no tasks", () => {
  assert.deepEqual(groupTasksByCategory([], categories), []);
  assert.deepEqual(
    groupTasksByCategory([task("plain")], categories).map((group) => group.id),
    ["uncategorized"],
  );
});

test("category counts include every configured category plus uncategorized", () => {
  const counts = categoryCounts(
    [task("one", { categoryId: "video" }), task("two"), task("three", { categoryId: "gone" })],
    categories,
  );

  assert.deepEqual(counts, [
    { id: ALL_GROUP_FILTER, name: "全部分类", count: 3 },
    { id: "category:video", name: "视频", count: 1 },
    { id: "category:document", name: "文档", count: 0 },
    { id: "uncategorized", name: "未分类", count: 2 },
  ]);
});

test("group filter matches only the chosen category or uncategorized bucket", () => {
  const video = task("video", { categoryId: "video" });
  const missing = task("missing", { categoryId: "gone" });

  assert.equal(taskMatchesGroup(video, ALL_GROUP_FILTER, categories), true);
  assert.equal(taskMatchesGroup(video, "category:video", categories), true);
  assert.equal(taskMatchesGroup(video, "category:document", categories), false);
  assert.equal(taskMatchesGroup(video, "uncategorized", categories), false);
  assert.equal(taskMatchesGroup(missing, "uncategorized", categories), true);
});

test("search matches filename, URL, category name and the uncategorized label", () => {
  const video = task("clip.mp4", { categoryId: "video", url: "https://cdn.test/a/clip" });
  const loose = task("misc.bin", { categoryId: null });

  assert.equal(taskMatchesSearch(video, "  CLIP.MP4 ", categories), true);
  assert.equal(taskMatchesSearch(video, "cdn.test", categories), true);
  assert.equal(taskMatchesSearch(video, "视频", categories), true);
  assert.equal(taskMatchesSearch(video, "文档", categories), false);
  assert.equal(taskMatchesSearch(loose, "未分类", categories), true);
  assert.equal(taskMatchesSearch(loose, "   ", categories), true);
});

test("task timestamp prefers completion, failure and pause times", () => {
  assert.deepEqual(taskTimestamp(task("done", {
    status: "completed",
    completedAt: "2026-12-23T10:00:00Z",
  })), {
    kind: "completed",
    label: "完成于",
    iso: "2026-12-23T10:00:00Z",
  });
  assert.deepEqual(taskTimestamp(task("failed", {
    status: "failed",
    updatedAt: "2026-12-23T11:00:00Z",
  })), {
    kind: "failed",
    label: "失败于",
    iso: "2026-12-23T11:00:00Z",
  });
  assert.deepEqual(taskTimestamp(task("paused", {
    status: "paused",
    updatedAt: "2026-12-23T12:00:00Z",
  })), {
    kind: "paused",
    label: "暂停于",
    iso: "2026-12-23T12:00:00Z",
  });
  assert.deepEqual(taskTimestamp(task("active", { status: "downloading" })), {
    kind: "updated",
    label: "更新于",
    iso: "2026-12-23T09:00:00Z",
  });
});

test("timestamp falls back past invalid or missing fields and never invents a date", () => {
  const completedNoDate = task("done", {
    status: "completed",
    completedAt: "not-a-date",
    createdAt: "2026-12-23T08:00:00Z",
  });
  assert.deepEqual(taskTimestamp(completedNoDate), {
    kind: "updated",
    label: "更新于",
    iso: "2026-12-23T09:00:00Z",
  });
  assert.equal(
    taskTimestamp(task("bad", {
      createdAt: "bad",
      updatedAt: "also-bad",
      completedAt: "still-bad",
      status: "completed",
    })),
    null,
  );
  assert.deepEqual(
    taskTimestamp(task("created", {
      createdAt: "2026-12-23T08:00:00Z",
      updatedAt: "bad",
    })),
    { kind: "created", label: "创建于", iso: "2026-12-23T08:00:00Z" },
  );
});

test("segment slices preserve real ranges and their individual fills", () => {
  const total = 1000;
  const segments = Array.from({ length: 32 }, (_, index) => {
    const start = index * 31;
    const end = index === 31 ? total : start + 31;
    return { start, end, done: Math.floor((end - start) / 2) };
  });

  const slices = buildProgressSlices(segments, total);

  assert.equal(slices.length, 32);
  assert.ok(Math.abs(slices.reduce((sum, slice) => sum + slice.widthPct, 0) - 100) < 1e-9);
  assert.equal(slices[0].start, 0);
  assert.equal(slices.at(-1).end, total);
  for (const slice of slices) {
    const expectedFill = (slice.done / (slice.end - slice.start)) * 100;
    assert.ok(Math.abs(slice.fillPct - expectedFill) < 1e-9);
    assert.ok(slice.widthPct > 0);
  }
});

test("invalid or missing segment plans fall back without inventing sub-bars", () => {
  const total = 100;
  assert.deepEqual(buildProgressSlices([], total), []);
  assert.deepEqual(buildProgressSlices(undefined, total), []);
  assert.deepEqual(buildProgressSlices([{ start: 0, end: 50, done: 10 }], total), []);
  assert.deepEqual(buildProgressSlices([{ start: 0, end: 50, done: 10 }, { start: 49, end: 100, done: 0 }], total), []);
  assert.deepEqual(buildProgressSlices([{ start: 0, end: 100, done: 101 }], total), []);
  assert.deepEqual(buildProgressSlices([{ start: 0, end: 100, done: -1 }], total), []);
  assert.deepEqual(buildProgressSlices([{ start: 0, end: 101, done: 0 }], total), []);
  assert.deepEqual(buildProgressSlices([{ start: 0, end: 100, done: 0 }], null), []);
});

test("manual reorder only applies to the flat queue-order view", () => {
  assert.equal(manualReorderEnabled("queue", false), true);
  assert.equal(manualReorderEnabled("queue", true), false);
  assert.equal(manualReorderEnabled("newest", false), false);
  assert.equal(manualReorderEnabled("name", false), false);
  assert.equal(manualReorderEnabled("progress", true), false);
});
