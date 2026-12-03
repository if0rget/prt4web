<script setup lang="ts">
import { invoke } from "@tauri-apps/api/core";
import { onBeforeUnmount, onMounted, ref } from "vue";

const props = defineProps<{ id: string }>();

// 窗口持续可见且获得焦点这么久之后，“允许”才可点（程序端另有同样的限制）。
const ARM_DELAY_MS = 1000;

const origin = ref<string | null>(null);
const loading = ref(true);
const answering = ref(false);
const armed = ref(false);
const message = ref("");

let armTimer: number | undefined;

// 弹窗时机由网页控制：防止用户本来要点在别处的连续点击落到“允许”上。
// 每次失焦、重新获得焦点或可见性变化都重新计时。
function rearm() {
  armed.value = false;
  window.clearTimeout(armTimer);
  armTimer = undefined;
  if (document.visibilityState === "visible" && document.hasFocus()) {
    armTimer = window.setTimeout(() => {
      armed.value = true;
    }, ARM_DELAY_MS);
  }
}

const events: [EventTarget, string][] = [
  [window, "focus"],
  [window, "blur"],
  [document, "visibilitychange"],
];

onMounted(async () => {
  for (const [target, name] of events) target.addEventListener(name, rearm);
  rearm();
  try {
    origin.value = await invoke<string | null>("authorization_origin", { id: props.id });
  } catch {
    origin.value = null;
  } finally {
    loading.value = false;
  }
});

onBeforeUnmount(() => {
  for (const [target, name] of events) target.removeEventListener(name, rearm);
  window.clearTimeout(armTimer);
});

// 答复后窗口由程序关闭。
async function answer(allow: boolean) {
  if (allow && !armed.value) return;
  answering.value = true;
  message.value = "";
  try {
    await invoke("resolve_authorization", { id: props.id, allow });
  } catch (e) {
    message.value = String(e);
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
      <!-- 两个按钮外观相同，都不自动获得焦点，回车不会触发“允许”。 -->
      <div class="actions">
        <button type="button" :disabled="answering || !armed" @click="answer(true)">
          {{ armed ? "允许" : "允许（请稍候）" }}
        </button>
        <button type="button" :disabled="answering" @click="answer(false)">拒绝</button>
      </div>
      <p v-if="message" class="message">{{ message }}</p>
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

.actions button {
  min-width: 7em;
}

.message {
  margin: 0.75em 0 0;
  font-size: 0.9em;
  color: #d1242f;
}
</style>
