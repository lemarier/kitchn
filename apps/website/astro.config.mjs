import starlight from "@astrojs/starlight";
import { defineConfig } from "astro/config";
import starlightLlmsTxt from "starlight-llms-txt";

const repository = "https://github.com/lemarier/kitchn";

export default defineConfig({
  site: "https://getkitchn.com",
  // The docs have no index of their own: their address opens the first page.
  redirects: { "/docs": "/docs/start/introduction/" },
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
      // llms.txt, llms-full.txt and llms-small.txt, built from these docs, so
      // an agent helping someone (install.txt sends it here) reads what the
      // guides say, never an older copy.
      plugins: [
        starlightLlmsTxt({
          details: [
            "kitchn is in development. Install the latest release with `curl -fsSL https://getkitchn.com/install.sh | sh`, or build it from source.",
            "To install kitchn for someone, follow https://getkitchn.com/install.txt: it checks the Mac, asks before every install or change, and never uses sudo.",
            "kitchn runs on macOS inside the Rex terminal app. Agents run only when the person or the sous-chef starts them, and nothing leaves the machine (a push, a pull request, a comment) without the person's yes.",
          ].join("\n\n"),
          customSets: [
            {
              label: "Start here",
              paths: ["docs/start/**"],
              description: "installing kitchn and a first kitchen, step by step",
            },
            {
              label: "Guides",
              paths: ["docs/guides/**"],
              description: "working with the sous-chef, the board, questions, landing and the rest",
            },
            {
              label: "Reference",
              paths: ["docs/reference/**"],
              description: "every command, every setting, and how kitchn uses Rex",
            },
          ],
          promote: ["docs/start/**"],
        }),
      ],
      title: "kitchn",
      description:
        "Run your coding agents as a brigade in Rex: one cook per task, an independent inspection, and your yes before anything leaves your machine.",
      favicon: "/favicon.svg",
      logo: { src: "./src/assets/mark.svg", alt: "" },
      social: [{ icon: "github", label: "GitHub", href: repository }],
      // The header names the landing page's other destinations too.
      components: { SocialIcons: "./src/components/DocsHeaderLinks.astro" },
      editLink: { baseUrl: `${repository}/edit/main/apps/website/` },
      customCss: ["./src/styles/theme.css"],
      head: [
        // The social card, as on the landing page (Starlight sets og:title
        // and og:description itself).
        { tag: "meta", attrs: { property: "og:image", content: "https://getkitchn.com/og.png" } },
        { tag: "meta", attrs: { property: "og:image:width", content: "1200" } },
        { tag: "meta", attrs: { property: "og:image:height", content: "630" } },
        { tag: "meta", attrs: { name: "twitter:card", content: "summary_large_image" } },
        {
          tag: "link",
          attrs: { rel: "preconnect", href: "https://fonts.gstatic.com", crossorigin: true },
        },
        {
          tag: "link",
          attrs: {
            rel: "stylesheet",
            href: "https://fonts.googleapis.com/css2?family=DM+Sans:opsz,wght@9..40,400;9..40,500;9..40,600;9..40,700&display=swap",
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
            "docs/guides/land",
            "docs/guides/adopt",
            "docs/guides/jobs",
            "docs/guides/memory-and-context",
            "docs/guides/tidy-and-dishwash",
            "docs/guides/updates",
            "docs/guides/code-hosts",
          ],
        },
        {
          label: "Reference",
          items: [
            "docs/reference/cli",
            "docs/reference/settings",
            "docs/reference/review-desk",
            "docs/reference/rex",
          ],
        },
        { label: "Project", items: ["docs/project/status"] },
      ],
    }),
  ],
});
