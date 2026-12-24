// getkitchn.com/install.sh: the repository's install.sh, copied at build,
// so `curl -fsSL https://getkitchn.com/install.sh | sh` installs kitchn.
import script from "../../../../install.sh?raw";

export function GET(): Response {
  return new Response(script, {
    headers: { "Content-Type": "text/x-shellscript; charset=utf-8" },
  });
}
