<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import { onMounted, ref } from "vue";

const props = defineProps<{ id: string }>();

const origin = ref<string | null>(null);
const loading = ref(true);
const answering = ref(false);

onMounted(async () => {
  try {
    origin.value = await invoke<string | null>("authorization_origin", { id: props.id });
  } catch {
    origin.value = null;
  } finally {
    loading.value = false;
  }
});

// 答复后窗口由程序关闭。
async function answer(allow: boolean) {
  answering.value = true;
  try {
    await invoke("resolve_authorization", { id: props.id, allow });
  } catch {
    answering.value = false;
  }
}
</script>

<template>
  <main class="authorize">
    <template v-if="origin">
      <p>以下网站请求使用本机打印机：</p>
      <!-- 来源来自网页的 Origin 头：只按纯文本显示，并完整换行显示，不截断。 -->
      <p class="origin"><strong>{{ origin }}</strong></p>
      <div class="actions">
        <button class="primary" :disabled="answering" @click="answer(true)">允许</button>
        <button :disabled="answering" @click="answer(false)">拒绝</button>
      </div>
    </template>
    <p v-else-if="!loading">该授权请求已失效。</p>
  </main>
</template>

<style scoped>
.authorize {
  padding: 20px 24px;
}

.origin {
  margin: 0.5em 0 1.5em;
  font-size: 1.1em;
  overflow-wrap: anywhere;
  word-break: break-all;
  white-space: normal;
}

.actions {
  display: flex;
  gap: 12px;
  justify-content: flex-end;
}
</style>
