export interface LibraryGuideMeta {
  slug: string
  title: string
  description: string
  date: string
  author: {
    name: string
    bio?: string
    avatar?: string
  }
  category: "Product" | "Tutorial" | "Architecture" | "Use Case" | "Release"
  tags: string[]
  readingTimeMinutes: number
  level: LibraryGuideLevel
  path: LibraryPathKey
  pathOrder: number
  concepts: string[]
  prerequisites: string[]
  outcome: string
  diagramType?: string
  knowledgeCheck: KnowledgeCheckData
}

export interface KnowledgeCheckData {
  question: string
  options: string[]
  answer: number
  explanation: string
}

export type LibraryGuideLevel = "Beginner" | "Intermediate" | "Deep Dive"

export type LibraryPathKey =
  | "crab-server"
  | "start-here"
  | "first-workflow"
  | "ml-workflows"
  | "core-internals"
  | "advanced-operations"

export interface LibraryPath {
  key: LibraryPathKey
  label: string
  description: string
  audience: string
  order: number
}

export const LIBRARY_PATHS: LibraryPath[] = [
  {
    key: "crab-server",
    label: "Crab Server",
    description:
      "Check a pull request, reproduce a query and verify a release on a shared server.",
    audience: "Reviewers, data teams and release engineers",
    order: 0,
  },
  {
    key: "start-here",
    label: "CLI fundamentals",
    description:
      "Choose between direct bucket access and Git LFS for large files.",
    audience: "New evaluators",
    order: 1,
  },
  {
    key: "first-workflow",
    label: "First CLI workflow",
    description:
      "Install Crab, publish and retrieve large files, understand its Git integration, and choose what to use next.",
    audience: "Hands-on users",
    order: 2,
  },
  {
    key: "ml-workflows",
    label: "ML Workflows",
    description:
      "Build, compare, version, and promote a production ML pipeline.",
    audience: "ML engineers and platform teams",
    order: 3,
  },
  {
    key: "core-internals",
    label: "Core Internals",
    description:
      "Follow the storage, deduplication, cache, and hydration pipeline.",
    audience: "Technical reviewers",
    order: 4,
  },
  {
    key: "advanced-operations",
    label: "Advanced Operations",
    description:
      "Diagnose concurrent pushes, plan a migration or work within a disk budget.",
    audience: "Platform and migration teams",
    order: 5,
  },
]

export const LIBRARY_LEVELS: LibraryGuideLevel[] = [
  "Beginner",
  "Intermediate",
  "Deep Dive",
]

export function getLibraryPath(key: LibraryPathKey): LibraryPath {
  return LIBRARY_PATHS.find((path) => path.key === key) ?? LIBRARY_PATHS[0]
}

export function getPathGuides(
  path: LibraryPathKey,
  posts: LibraryGuideMeta[]
): LibraryGuideMeta[] {
  return posts
    .filter((post) => post.path === path)
    .sort((a, b) => a.pathOrder - b.pathOrder)
}

export function getAdjacentPathGuides(
  post: LibraryGuideMeta,
  posts: LibraryGuideMeta[]
): {
  previous?: LibraryGuideMeta
  next?: LibraryGuideMeta
} {
  const pathPosts = getPathGuides(post.path, posts)
  const index = pathPosts.findIndex((candidate) => candidate.slug === post.slug)

  if (index < 0) return {}

  return {
    previous: pathPosts[index - 1],
    next: pathPosts[index + 1],
  }
}

/**
 * Filters posts by category. Returns all posts when category is "All".
 */
export function filterByCategory(
  category: string,
  posts: LibraryGuideMeta[]
): LibraryGuideMeta[] {
  if (category === "All") return posts
  return posts.filter((post) => post.category === category)
}

/**
 * Filters posts by tag. Returns all posts when tag is empty or undefined.
 */
export function filterByTag(
  tag: string | undefined,
  posts: LibraryGuideMeta[]
): LibraryGuideMeta[] {
  if (!tag) return posts
  const normalized = tag.toLowerCase()
  return posts.filter(
    (post) =>
      post.tags.some((t) => t.toLowerCase() === normalized) ||
      post.concepts.some((concept) => concept.toLowerCase() === normalized)
  )
}

/**
 * Searches posts by case-insensitive substring match in title, description, or tags.
 * Returns all posts if query is empty after trimming.
 */
export function searchPosts(
  query: string,
  posts: LibraryGuideMeta[]
): LibraryGuideMeta[] {
  const trimmed = query.trim().toLowerCase()
  if (trimmed === "") return posts
  return posts.filter(
    (post) =>
      post.title.toLowerCase().includes(trimmed) ||
      post.description.toLowerCase().includes(trimmed) ||
      post.outcome.toLowerCase().includes(trimmed) ||
      post.level.toLowerCase().includes(trimmed) ||
      getLibraryPath(post.path).label.toLowerCase().includes(trimmed) ||
      post.concepts.some((concept) =>
        concept.toLowerCase().includes(trimmed)
      ) ||
      post.tags.some((t) => t.toLowerCase().includes(trimmed))
  )
}

export function filterByPath(
  path: string,
  posts: LibraryGuideMeta[]
): LibraryGuideMeta[] {
  if (path === "All") return posts
  return posts.filter((post) => post.path === path)
}

export function filterByLevel(
  level: string,
  posts: LibraryGuideMeta[]
): LibraryGuideMeta[] {
  if (level === "All") return posts
  return posts.filter((post) => post.level === level)
}

/**
 * Returns up to 3 related posts from the same category, excluding the
 * given post. Prefer the same learning path and shared concepts, then
 * fall back to category and recency.
 */
export function getRelatedGuides(
  post: LibraryGuideMeta,
  allPosts: LibraryGuideMeta[]
): LibraryGuideMeta[] {
  return allPosts
    .filter((p) => p.slug !== post.slug)
    .map((candidate) => {
      const sharedConcepts = candidate.concepts.filter((concept) =>
        post.concepts.includes(concept)
      ).length
      const pathScore = candidate.path === post.path ? 4 : 0
      const categoryScore = candidate.category === post.category ? 2 : 0

      return {
        candidate,
        score: pathScore + categoryScore + sharedConcepts,
      }
    })
    .sort((a, b) => {
      if (b.score !== a.score) return b.score - a.score
      return (
        new Date(b.candidate.date).getTime() -
        new Date(a.candidate.date).getTime()
      )
    })
    .map(({ candidate }) => candidate)
    .slice(0, 3)
}
