<script setup lang="ts">
import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { onMounted, ref } from "vue";

interface CertInfo {
  dnsNames: string[];
  notAfter: string;
  expired: boolean;
}

const port = ref<number | null>(null);
const version = ref("");
const autostart = ref(false);
const origins = ref<string[]>([]);
const error = ref("");
const cert = ref<CertInfo | null>(null);
const tlsPort = ref<number | null>(null);
const certBusy = ref(false);
const certError = ref("");

async function refreshCertificate() {
  [cert.value, tlsPort.value] = await Promise.all([
    invoke<CertInfo | null>("certificate_info"),
    invoke<number | null>("tls_port"),
  ]);
}

function formatTime(rfc3339: string): string {
  const d = new Date(rfc3339);
  return Number.isNaN(d.getTime()) ? rfc3339 : d.toLocaleString("zh-CN");
}

const PEM_FILTERS = [
  { name: "PEM 文件", extensions: ["pem", "crt", "cer", "key"] },
  { name: "所有文件", extensions: ["*"] },
];

async function importCertificate() {
  certError.value = "";
  const certPath = await open({ title: "选择证书文件（PEM）", multiple: false, directory: false, filters: PEM_FILTERS });
  if (typeof certPath !== "string") return;
  const keyPath = await open({ title: "选择私钥文件（PEM）", multiple: false, directory: false, filters: PEM_FILTERS });
  if (typeof keyPath !== "string") return;
  certBusy.value = true;
  try {
    await invoke<CertInfo>("import_certificate", { certPath, keyPath });
    await refreshCertificate();
  } catch (e) {
    certError.value = `导入失败：${e}`;
  } finally {
    certBusy.value = false;
  }
}

async function removeCertificate() {
  certError.value = "";
  certBusy.value = true;
  try {
    await invoke("remove_certificate");
    await refreshCertificate();
  } catch (e) {
    certError.value = `移除失败：${e}`;
  } finally {
    certBusy.value = false;
  }
}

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
    await Promise.all([refreshOrigins(), refreshCertificate()]);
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

    <h2>HTTPS 证书</h2>
    <template v-if="cert">
      <dl class="info">
        <dt>域名</dt>
        <dd>
          <span v-for="name in cert.dnsNames" :key="name" class="dns-name">{{ name }}</span>
        </dd>
        <dt>到期时间</dt>
        <dd>
          {{ formatTime(cert.notAfter) }}
          <span v-if="cert.expired" class="error">证书已过期</span>
        </dd>
        <dt>HTTPS 端口</dt>
        <dd>
          <template v-if="tlsPort !== null">{{ tlsPort }}</template>
          <span v-else class="error">未能启动（端口可能被占用）</span>
        </dd>
      </dl>
      <button class="cert-action" :disabled="certBusy" @click="removeCertificate">移除</button>
    </template>
    <template v-else>
      <p class="hint">
        HTTPS 网页可能无法访问 http://127.0.0.1。导入一张你自己域名的证书（该域名解析到
        127.0.0.1），网页即可通过 https://域名:端口 访问本程序。需要依次选择证书文件和私钥文件（PEM 格式）。
      </p>
      <button class="cert-action" :disabled="certBusy" @click="importCertificate">导入证书</button>
    </template>
    <p v-if="certError" class="error">{{ certError }}</p>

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

.empty,
.hint {
  opacity: 0.7;
}

.hint {
  margin: 0 0 8px;
}

.dns-name {
  display: block;
  overflow-wrap: anywhere;
}

.cert-action {
  margin-top: 8px;
}

.error {
  color: #d1242f;
}
</style>
