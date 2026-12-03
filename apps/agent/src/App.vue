<script setup lang="ts">
import AuthorizeView from "./AuthorizeView.vue";
import SettingsView from "./SettingsView.vue";

// 路由写在 URL 的 hash 里：#/authorize?id=<id> 或 #/settings。窗口打开后不会切换页面。
const [path, query = ""] = window.location.hash.replace(/^#/, "").split("?", 2);
const authorizeId = new URLSearchParams(query).get("id") ?? "";
</script>

<template>
  <AuthorizeView v-if="path === '/authorize'" :id="authorizeId" />
  <SettingsView v-else-if="path === '/settings'" />
</template>

<style>
:root {
  font-family: system-ui, -apple-system, "Segoe UI", "Noto Sans CJK SC", "Microsoft YaHei", sans-serif;
  font-size: 15px;
  line-height: 1.5;
  color: #1f2328;
  background: #ffffff;
}

@media (prefers-color-scheme: dark) {
  :root {
    color: #e6e6e6;
    background: #1e1e1e;
  }
}

body {
  margin: 0;
}

button {
  font: inherit;
  padding: 0.35em 1.1em;
  border-radius: 6px;
  border: 1px solid #8c959f;
  background: transparent;
  color: inherit;
  cursor: pointer;
}

button.primary {
  background: #1f6feb;
  border-color: #1f6feb;
  color: #ffffff;
}

button:disabled {
  opacity: 0.6;
  cursor: default;
}
</style>
