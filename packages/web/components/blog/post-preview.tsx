import { ArrowUpRight } from "lucide-react"
import Image from "next/image"
import Link from "next/link"
import { formatBlogDate } from "@/lib/blog-date"
import type { BlogPostMeta } from "@/lib/blog-posts"
import { cn } from "@/lib/utils"

export function PostByline({ post }: { post: BlogPostMeta }) {
  return (
    <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted-foreground">
      <span className="font-semibold text-primary">{post.category}</span>
      <time dateTime={post.date}>{formatBlogDate(post.date, "short")}</time>
      <span>{post.readingTimeMinutes} min read</span>
    </div>
  )
}

export function PostPreview({
  post,
  featured = false,
}: {
  post: BlogPostMeta
  featured?: boolean
}) {
  return (
    <Link
      href={`/blog/${post.slug}`}
      prefetch={false}
      className={cn(
        "group block",
        featured &&
          (post.cover
            ? "grid items-center gap-7 md:grid-cols-[1.25fr_1fr] lg:gap-14"
            : "max-w-xl md:max-lg:max-w-[65vw]")
      )}
    >
      {post.cover && (
        <div className="overflow-hidden rounded-xl">
          <Image
            src={post.cover}
            alt=""
            width={1120}
            height={590}
            loading={featured ? "eager" : "lazy"}
            className="aspect-[1.9] w-full object-cover group-hover:scale-[1.025] motion-safe:transition-transform motion-safe:duration-500"
          />
        </div>
      )}
      <div className={cn(post.cover && !featured && "mt-5")}>
        <PostByline post={post} />
        <h2
          className={cn(
            "mt-3 flex items-start gap-3 font-bold text-balance group-hover:text-primary",
            featured
              ? "text-3xl lg:text-[2.65rem] lg:leading-[1.08]"
              : "text-2xl"
          )}
        >
          {post.title}
          {!featured && (
            <ArrowUpRight className="mt-1 ml-auto shrink-0" size={20} />
          )}
        </h2>
        <p
          className={cn(
            "mt-3 leading-7 text-muted-foreground",
            featured && "lg:text-lg"
          )}
        >
          {featured ? post.description : post.excerpt}
        </p>
        {featured && (
          <span className="mt-6 inline-flex items-center gap-1.5 font-semibold underline-offset-4 group-hover:underline">
            Read the story <ArrowUpRight size={17} />
          </span>
        )}
      </div>
    </Link>
  )
}
