import type { LucideIcon } from "lucide-react"
import {
  Bell,
  BookOpen,
  Bot,
  Boxes,
  Bug,
  CircleDot,
  CloudUpload,
  Copy,
  Database,
  Download,
  Droplets,
  FileSearch,
  FileSpreadsheet,
  FolderGit,
  FolderOpen,
  GitBranch,
  GitPullRequest,
  Globe,
  HardDrive,
  Kanban,
  Layers,
  Library,
  Lock,
  Network,
  Package,
  PenTool,
  Play,
  Plus,
  Rocket,
  Search,
  Server,
  ServerCog,
  Settings,
  ShieldCheck,
  Table2,
  Terminal,
  Upload,
  Wind,
  Workflow,
  Wrench,
  Zap,
} from "lucide-react"

/**
 * Icon mapping for all docs sidebar items (sections and sub-sections).
 * Keys are slug paths matching the sidebar navigation structure.
 */
export const docsSidebarIcons: Record<string, LucideIcon> = {
  // Top-level sections
  server: Server,
  quickstart: Rocket,
  git: GitBranch,
  "github-cli": Terminal,
  repositories: FolderGit,
  "collaboration/issues": CircleDot,
  "collaboration/pull-requests": GitPullRequest,
  "collaboration/projects": Kanban,
  "collaboration/notifications": Bell,
  access: ShieldCheck,
  models: Boxes,
  datasets: FileSpreadsheet,
  tables: Table2,
  packages: Package,
  integrations: Network,
  deployment: CloudUpload,
  operations: ServerCog,
  architecture: Layers,
  design: PenTool,
  guides: BookOpen,
  reference: Library,
  workflow: Workflow,
  workflows: Workflow,
  "getting-started": Rocket,
  "daily-workflow": FolderOpen,
  "file-inspection": FileSearch,
  authentication: ShieldCheck,
  storage: HardDrive,
  "cache-service": Database,
  automation: Play,
  agent: Bot,
  "virtual-filesystem": Globe,
  diagnostics: Wrench,
  installation: Download,
  configuration: Settings,
  commands: Terminal,
  troubleshooting: Bug,

  // Sub-sections: getting-started
  "getting-started/quickstart": Zap,
  "getting-started/first-repo": FolderGit,

  // Sub-sections: commands
  "commands/add": Plus,
  "commands/push": Upload,
  "commands/clone": Copy,
  "commands/hydrate": Droplets,
  "commands/dehydrate": Wind,

  // Sub-sections: configuration
  "configuration/auth": ShieldCheck,
  "configuration/cache": HardDrive,
  "configuration/remotes": Globe,
}

/**
 * Returns the Lucide icon component for a given sidebar slug,
 * or undefined if no icon is mapped for that slug.
 */
export function getSidebarIcon(slug: string): LucideIcon | undefined {
  return docsSidebarIcons[slug]
}
