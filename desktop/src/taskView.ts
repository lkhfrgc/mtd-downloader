import type { Category, SegmentProgress, TaskRecord } from "./types";

export const ALL_GROUP_FILTER = "all";
export const UNCATEGORIZED_GROUP = "uncategorized";

export type TaskSort = "newest" | "queue" | "name" | "progress";

/** Reordering walks the flat queue timeline; hidden category peers would make it jump. */
export function manualReorderEnabled(sort: TaskSort, groupByCategory: boolean): boolean {
  return sort === "queue" && !groupByCategory;
}

export function categoryGroupId(categoryId: string): string {
  return `category:${categoryId}`;
}

export interface TaskGroup {
  id: string;
  name: string;
  tasks: TaskRecord[];
}

export interface CategoryCount {
  id: string;
  name: string;
  count: number;
}

function groupForTask(
  task: TaskRecord,
  categories: Category[],
): { id: string; name: string } {
  const category = task.categoryId
    ? categories.find((candidate) => candidate.id === task.categoryId)
    : undefined;
  return category
    ? { id: categoryGroupId(category.id), name: category.name }
    : { id: UNCATEGORIZED_GROUP, name: "未分类" };
}

export function groupTasksByCategory(
  tasks: TaskRecord[],
  categories: Category[],
): TaskGroup[] {
  const groups: TaskGroup[] = categories.map((category) => ({
    id: categoryGroupId(category.id),
    name: category.name,
    tasks: [],
  }));
  const byId = new Map(groups.map((group) => [group.id, group]));
  const uncategorized: TaskGroup = {
    id: UNCATEGORIZED_GROUP,
    name: "未分类",
    tasks: [],
  };
  byId.set(uncategorized.id, uncategorized);

  for (const task of tasks) {
    const group = groupForTask(task, categories);
    byId.get(group.id)?.tasks.push(task);
  }

  return [...groups, uncategorized].filter((group) => group.tasks.length > 0);
}

export function categoryCounts(
  tasks: TaskRecord[],
  categories: Category[],
): CategoryCount[] {
  const counts = new Map<string, number>();
  for (const category of categories) {
    counts.set(categoryGroupId(category.id), 0);
  }
  counts.set(UNCATEGORIZED_GROUP, 0);

  for (const task of tasks) {
    const id = groupForTask(task, categories).id;
    counts.set(id, (counts.get(id) ?? 0) + 1);
  }

  return [
    { id: ALL_GROUP_FILTER, name: "全部分类", count: tasks.length },
    ...categories.map((category) => ({
      id: categoryGroupId(category.id),
      name: category.name,
      count: counts.get(categoryGroupId(category.id)) ?? 0,
    })),
    {
      id: UNCATEGORIZED_GROUP,
      name: "未分类",
      count: counts.get(UNCATEGORIZED_GROUP) ?? 0,
    },
  ];
}

export function taskMatchesGroup(
  task: TaskRecord,
  groupFilter: string,
  categories: Category[],
): boolean {
  return groupFilter === ALL_GROUP_FILTER || groupForTask(task, categories).id === groupFilter;
}

export function taskMatchesSearch(
  task: TaskRecord,
  query: string,
  categories: Category[],
): boolean {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle) return true;
  const group = groupForTask(task, categories);
  return [task.name, task.url, group.name].some((value) =>
    value.toLocaleLowerCase().includes(needle),
  );
}

export type TaskTimestampKind =
  | "created"
  | "updated"
  | "failed"
  | "paused"
  | "completed";

export interface TaskTimestamp {
  kind: TaskTimestampKind;
  label: string;
  iso: string;
}

function validIso(value: string | null | undefined): string | null {
  if (!value) return null;
  return Number.isNaN(Date.parse(value)) ? null : value;
}

function timestamp(
  kind: TaskTimestampKind,
  label: string,
  iso: string | null,
): TaskTimestamp | null {
  return iso ? { kind, label, iso } : null;
}

/**
 * Pick the most useful visible timestamp for a task row while keeping the
 * label honest about which event the time represents.
 */
export function taskTimestamp(task: TaskRecord): TaskTimestamp | null {
  const created = validIso(task.createdAt);
  const updated = validIso(task.updatedAt);
  const completed = validIso(task.completedAt);

  if (task.status === "completed") {
    return (
      timestamp("completed", "完成于", completed) ??
      timestamp("updated", "更新于", updated) ??
      timestamp("created", "创建于", created)
    );
  }
  if (task.status === "failed") {
    return (
      timestamp("failed", "失败于", updated) ??
      timestamp("created", "创建于", created)
    );
  }
  if (task.status === "paused") {
    return (
      timestamp("paused", "暂停于", updated) ??
      timestamp("created", "创建于", created)
    );
  }
  return (
    timestamp("updated", "更新于", updated) ??
    timestamp("created", "创建于", created)
  );
}

export interface ProgressSlice extends SegmentProgress {
  key: string;
  widthPct: number;
  fillPct: number;
}

/**
 * Turn the engine's real range plan into flex/percent geometry. Anything that
 * is not a complete, contiguous plan returns [] so the caller can fall back to
 * one plain progress bar rather than showing invented sub-segments.
 */
export function buildProgressSlices(
  segments: SegmentProgress[] | null | undefined,
  totalBytes: number | null | undefined,
): ProgressSlice[] {
  if (
    !segments ||
    segments.length === 0 ||
    !totalBytes ||
    !Number.isFinite(totalBytes) ||
    totalBytes <= 0
  ) {
    return [];
  }

  let position = 0;
  for (const segment of segments) {
    const length = segment.end - segment.start;
    if (
      !Number.isFinite(segment.start) ||
      !Number.isFinite(segment.end) ||
      !Number.isFinite(segment.done) ||
      segment.start !== position ||
      length <= 0 ||
      segment.end > totalBytes ||
      segment.done < 0 ||
      segment.done > length
    ) {
      return [];
    }
    position = segment.end;
  }
  if (position !== totalBytes) return [];

  return segments.map((segment, index) => {
    const length = segment.end - segment.start;
    return {
      ...segment,
      key: `${index}-${segment.start}-${segment.end}`,
      widthPct: (length / totalBytes) * 100,
      fillPct: (segment.done / length) * 100,
    };
  });
}
