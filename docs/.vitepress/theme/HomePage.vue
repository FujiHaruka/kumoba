<script setup lang="ts">
import { useData } from "vitepress";
import { computed } from "vue";

type Action = { text: string; link: string; brand?: boolean };
type Feature = { title: string; details: string };
type Home = {
  badge: string;
  title: string;
  tagline: string;
  actions: Action[];
  terminal: string;
  featuresTitle: string;
  features: Feature[];
  codeTitle: string;
  quickstartTitle: string;
};
type Line = { kind: "cmd" | "out" | "note"; text: string };

const { frontmatter, theme } = useData();
const home = computed(() => frontmatter.value.home as Home);

const lines: Line[] = [
  { kind: "cmd", text: "curl -fsSL https://kumoba.dev/install.sh | bash" },
  { kind: "cmd", text: "kumobad &" },
  { kind: "cmd", text: "kumoba run -- python3 -c 'print(21 * 2)'" },
  { kind: "out", text: "42" },
  { kind: "note", text: "# a sandbox that stays around" },
  { kind: "cmd", text: "id=$(kumoba create --image default -q)" },
  { kind: "cmd", text: 'kumoba start "$id" -q' },
  { kind: "cmd", text: 'kumoba exec "$id" -- pip install requests' },
  { kind: "note", text: "# the desktop, live in your browser" },
  { kind: "cmd", text: 'kumoba desktop "$id" --user kumoba --open' },
];
</script>

<template>
  <div class="k-home">
    <section class="k-hero">
      <div class="k-hero-copy">
        <a class="k-badge" href="/changelog">
          <span class="k-badge-dot" aria-hidden="true"></span>
          <span>{{ theme.release }} · {{ home.badge }}</span>
        </a>
        <h1 class="k-title">{{ home.title }}</h1>
        <p class="k-tagline">{{ home.tagline }}</p>
        <div class="k-actions">
          <a
            v-for="action in home.actions"
            :key="action.link"
            class="k-button"
            :class="{ 'k-button-brand': action.brand }"
            :href="action.link"
          >{{ action.text }}</a>
        </div>
      </div>
      <figure class="k-terminal">
        <div class="k-terminal-bar" aria-hidden="true">
          <span></span><span></span><span></span>
        </div>
        <figcaption class="visually-hidden">{{ home.terminal }}</figcaption>
        <pre class="k-terminal-body" tabindex="0"><code><template v-for="(line, index) in lines" :key="index"><span :class="`k-${line.kind}`"><span v-if="line.kind === 'cmd'" class="k-prompt" aria-hidden="true">$ </span>{{ line.text }}</span>
</template></code></pre>
      </figure>
    </section>

    <section class="k-section" aria-labelledby="k-features">
      <h2 id="k-features" class="k-heading">{{ home.featuresTitle }}</h2>
      <ul class="k-features">
        <li v-for="feature in home.features" :key="feature.title" class="k-feature">
          <h3>{{ feature.title }}</h3>
          <p>{{ feature.details }}</p>
        </li>
      </ul>
    </section>

    <section class="k-section k-split" aria-labelledby="k-code">
      <div class="k-split-text">
        <h2 id="k-code" class="k-heading">{{ home.codeTitle }}</h2>
        <slot name="code-text" />
      </div>
      <div class="k-split-code">
        <slot name="code" />
      </div>
    </section>

    <section class="k-section k-quickstart" aria-labelledby="k-quickstart">
      <h2 id="k-quickstart" class="k-heading">{{ home.quickstartTitle }}</h2>
      <slot name="quickstart" />
    </section>

    <slot />
  </div>
</template>
