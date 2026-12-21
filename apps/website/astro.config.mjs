import starlight from "@astrojs/starlight";
import { defineConfig } from "astro/config";

const repository = "https://github.com/lemarier/kitchn";

export default defineConfig({
  site: "https://getkitchn.com",
  // Screenshots of the dev server are for comparing designs: no toolbar.
  devToolbar: { enabled: false },
  // The players are imported only when a recording scrolls near. Bundled
  // up front, the dev server does not discover them late, re-bundle, and
  // fail the import the page already made ("Could not load the recording").
  vite: {
    optimizeDeps: {
      include: ["asciinema-player", "@xterm/xterm", "@xterm/addon-webgl"],
    },
  },
  integrations: [
    starlight({
      title: "kitchn",
      description:
        "Run your coding agents as a brigade in Rex: one cook per task, an independent inspection, and your yes before anything leaves your machine.",
      favicon: "/favicon.svg",
      logo: { src: "./src/assets/mark.svg", alt: "" },
      social: [{ icon: "github", label: "GitHub", href: repository }],
      editLink: { baseUrl: `${repository}/edit/main/apps/website/` },
      customCss: ["./src/styles/theme.css"],
      head: [
        {
          tag: "link",
          attrs: { rel: "preconnect", href: "https://fonts.gstatic.com", crossorigin: true },
        },
        {
          tag: "link",
          attrs: {
            rel: "stylesheet",
            href: "https://fonts.googleapis.com/css2?family=Big+Shoulders+Display:wght@700;900&family=Hanken+Grotesk:wght@400;500;700&family=IBM+Plex+Mono:wght@400;600&display=swap",
          },
        },
      ],
      sidebar: [
        {
          label: "Start here",
          items: [
            "docs/start/introduction",
            "docs/start/install",
            "docs/start/quickstart",
            "docs/start/glossary",
          ],
        },
        {
          label: "Concepts",
          items: ["docs/concepts/roles", "docs/concepts/authority"],
        },
        {
          label: "Guides",
          items: [
            "docs/guides/sous-chef",
            "docs/guides/board",
            "docs/guides/questions",
            "docs/guides/memory-and-context",
            "docs/guides/tidy-and-dishwash",
            "docs/guides/updates",
            "docs/guides/code-hosts",
          ],
        },
        {
          label: "Reference",
          items: ["docs/reference/cli", "docs/reference/settings", "docs/reference/review-desk"],
        },
        { label: "Project", items: ["docs/project/status"] },
      ],
    }),
  ],
});
