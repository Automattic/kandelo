import * as React from "react";
import { countUsage } from "./usage-events";

export const CommunityLinks: React.FC = () => <nav className="kcommunity-links" aria-label="Kandelo community">
  <a href="https://github.com/Automattic/kandelo/issues/new?template=feedback.yml" target="_blank" rel="noopener noreferrer" onClick={() => countUsage("link.opened", { link: "feedback" })}>Send feedback</a>
  <a href="https://kandelo.blog/" target="_blank" rel="noopener noreferrer" onClick={() => countUsage("link.opened", { link: "blog" })}>Follow the blog</a>
  <a href="https://github.com/Automattic/kandelo" target="_blank" rel="noopener noreferrer" onClick={() => countUsage("link.opened", { link: "github" })}>GitHub repository</a>
</nav>;
