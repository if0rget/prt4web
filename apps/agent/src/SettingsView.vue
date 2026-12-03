<script setup lang="ts">
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { onMounted, ref } from "vue";

const port = ref<number | null>(null);
const version = ref("");
const autostart = ref(false);
const origins = ref<string[]>([]);
const error = ref("");

async function refreshOrigins() {
  origins.value = await invoke<string[]>("list_origins");
}

onMounted(async () => {
  try {
    [port.value, version.value, autostart.value] = await Promise.all([
      invoke<number>("server_port"),
      getVersion(),
      invoke<boolean>("autostart_enabled"),
    ]);
    await refreshOrigins();
  } catch (e) {
    error.value = `读取设置失败：${e}`;
  }
});

async function toggleAutostart(event: Event) {
  const enabled = (event.target as HTMLInputElement).checked;
  try {
    await invoke("set_autostart", { enabled });
    autostart.value = enabled;
    error.value = "";
  } catch (e) {
    (event.target as HTMLInputElement).checked = autostart.value;
    error.value = `修改开机自启失败：${e}`;
  }
}

async function revoke(origin: string) {
  try {
    await invoke("revoke_origin", { origin });
    await refreshOrigins();
    error.value = "";
  } catch (e) {
    error.value = `移除失败：${e}`;
  }
}
</script>

<template>
  <main class="settings">
    <h1>prt4web 设置</h1>

    <dl class="info">
      <dt>服务端口</dt>
      <dd>{{ port ?? "—" }}</dd>
      <dt>版本</dt>
      <dd>{{ version || "—" }}</dd>
    </dl>

    <label class="autostart">
      <input type="checkbox" :checked="autostart" @change="toggleAutostart" />
      开机时自动启动
    </label>

    <h2>已授权的网站</h2>
    <p v-if="origins.length === 0" class="empty">暂无</p>
    <ul v-else class="origins">
      <li v-for="origin in origins" :key="origin">
        <span class="origin">{{ origin }}</span>
        <button @click="revoke(origin)">移除</button>
      </li>
    </ul>

    <p v-if="error" class="error">{{ error }}</p>
  </main>
</template>

<style scoped>
.settings {
  padding: 16px 24px;
}

h1 {
  font-size: 1.3em;
  margin: 0 0 12px;
}

h2 {
  font-size: 1.05em;
  margin: 20px 0 8px;
}

.info {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 4px 16px;
  margin: 0;
}

.info dd {
  margin: 0;
}

.autostart {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 16px;
}

.origins {
  list-style: none;
  padding: 0;
  margin: 0;
}

.origins li {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 6px 0;
  border-bottom: 1px solid #8c959f40;
}

.origin {
  overflow-wrap: anywhere;
}

.empty {
  opacity: 0.7;
}

.error {
  color: #d1242f;
}
</style>
