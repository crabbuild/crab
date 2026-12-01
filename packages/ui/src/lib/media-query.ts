import { useEffect, useState } from "react";

// Layout decisions that change component props (not only CSS) need the media
// query in React state; CSS cannot switch the diff renderer between split and
// unified.
export function useMediaQuery(query: string) {
  const [matches, setMatches] = useState(() => matchMedia(query).matches);
  useEffect(() => {
    const media = matchMedia(query);
    const update = () => setMatches(media.matches);
    update();
    media.addEventListener("change", update);
    return () => media.removeEventListener("change", update);
  }, [query]);
  return matches;
}
