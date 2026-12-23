<script setup>
import { ref, reactive, computed, watch, onMounted, onBeforeUnmount } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

const page = ref('home')
const loading = ref(true)
const busy = ref('')
const dash = reactive({ appVersion: '', config: {}, instances: [], runningCount: 0, configFile: '' })
const backups = ref([])
const localVersions = ref([])
const latest = ref(null)
const downloads = ref([])
const releases = ref([])
const releasesLoading = ref(false)
const releasesError = ref('')
const checking = ref(false)
const latestError = ref('')
const toast = reactive({ text: '', bad: false, timer: null })
const job = reactive({ active: false, operation: '', title: '', detail: '', percent: null, startedAt: 0, now: 0 })
const jobPercent = computed(() => job.percent === null ? null : Math.min(100, Math.max(0, Math.round(job.percent))))
const jobElapsed = computed(() => {
  if (!job.active) return '00:00'
  const seconds = Math.max(0, Math.floor((job.now - job.startedAt) / 1000))
  return `${String(Math.floor(seconds / 60)).padStart(2, '0')}:${String(seconds % 60).padStart(2, '0')}`
})
let pollTimer = null
let elapsedTimer = null
let unlistenProgress = null

const nav = [
  { id: 'home', label: '实例首页', ico: '◈' },
  { id: 'create', label: '创建实例', ico: '＋' },
  { id: 'downloads', label: '下载管理', ico: '↓' },
  { id: 'backups', label: '备份管理', ico: '▣' },
  { id: 'settings', label: '设置', ico: '⚙' },
]
const titles = { home: '让每个实例，各得其所。', create: '创建新实例', downloads: '下载管理', backups: '备份管理', settings: '设置' }
const kindNames = { full: '完整备份', config: '配置备份', plugins: '插件备份', workspace: '工作区备份' }
const sourceNames = { download: '下载管理版本', 'official-local': '本机官方程序', restore: '从备份恢复' }
const statusNames = { running: '运行中', starting: '启动中', notRunning: '未启动', stopped: '已停止', error: '异常退出' }

function notify(text, bad = false) {
  clearTimeout(toast.timer)
  toast.text = text; toast.bad = bad
  toast.timer = setTimeout(() => { toast.text = '' }, 5200)
}
async function call(cmd, args = {}) {
  try { return await invoke(cmd, args) } catch (e) { throw new Error(typeof e === 'string' ? e : (e?.message || String(e))) }
}
async function refresh(quiet = false) {
  try {
    const d = await call('get_dashboard')
    Object.assign(dash, d)
    if (page.value === 'backups') backups.value = await call('list_backups')
  } catch (e) { if (!quiet) notify(e.message, true) }
  finally { loading.value = false }
}
function go(id) {
  page.value = id
  if (id === 'backups') loadBackups()
  if (id === 'create') loadCreateData()
  if (id === 'downloads') loadDownloadsPage()
  if (id === 'settings') resetSettings()
}
function beginJob(operation, title, detail) {
  Object.assign(job, { active: true, operation, title, detail, percent: null, startedAt: Date.now(), now: Date.now() })
  clearInterval(elapsedTimer)
  elapsedTimer = setInterval(() => { job.now = Date.now() }, 250)
}
function endJob() {
  clearInterval(elapsedTimer)
  elapsedTimer = null
  Object.assign(job, { active: false, operation: '', percent: null })
}
function onTaskProgress(payload) {
  if (!job.active || !payload || payload.operation !== job.operation) return
  if (typeof payload.title === 'string' && payload.title) job.title = payload.title
  if (typeof payload.detail === 'string') job.detail = payload.detail
  if (typeof payload.percent === 'number' && Number.isFinite(payload.percent)) {
    const next = Math.min(100, Math.max(0, Math.round(payload.percent)))
    job.percent = job.percent === null ? next : Math.max(job.percent, next)
  }
  job.now = Date.now()
}
async function act(key, fn, ok, progress = null) {
  // The full-window progress layer is the single user-facing gate. Controls stay enabled;
  // backend per-resource locks remain the authority for concurrent operations.
  if (busy.value) return null
  busy.value = key
  if (progress) beginJob(progress.operation, progress.title, progress.detail)
  const startedAt = Date.now()
  try { const r = await fn(); if (ok) notify(typeof ok === 'function' ? ok(r) : ok); await refresh(true); return r }
  catch (e) { notify(e.message, true); return null }
  finally {
    if (progress) {
      // Keep very fast tasks visible long enough to register as handled, never as a flash.
      const remaining = 480 - (Date.now() - startedAt)
      if (remaining > 0) await new Promise(resolve => setTimeout(resolve, remaining))
      endJob()
    }
    busy.value = ''
  }
}
const start = (i) => act('start-' + i.id, () => call('start_instance', { id: i.id }), `「${i.name}」已启动`, { operation: 'start_instance', title: '正在启动实例…', detail: `正在准备「${i.name}」的运行环境…` })
const stop = (i) => act('stop-' + i.id, () => call('stop_instance', { id: i.id }), `「${i.name}」已停止`, { operation: 'stop_instance', title: '正在停止实例…', detail: `正在请求「${i.name}」保存数据并安全退出…` })
const duplicate = (i) => act('copy-' + i.id, () => call('duplicate_instance', { id: i.id }), r => `已创建「${r.name}」，配置、会话与插件已复制，工作区是新的空白目录。`, { operation: 'duplicate_instance', title: '正在复制实例…', detail: `正在复制「${i.name}」的配置、会话与插件…` })
function formatSize(n) { if (!n) return '0 B'; if (n > 1073741824) return (n / 1073741824).toFixed(2) + ' GB'; if (n > 1048576) return (n / 1048576).toFixed(1) + ' MB'; if (n > 1024) return (n / 1024).toFixed(1) + ' KB'; return n + ' B' }
function formatTime(s) { if (!s) return '—'; const d = new Date(s); return isNaN(d) ? s : d.toLocaleString('zh-CN', { hour12: false }) }
function shortPath(p) { return p || '—' }
// Create — downloaded versions are the first choice; the only remote source is the official
// desktop download endpoint. Download controls live here instead of a separate workbench page.
const form = reactive({ name: '', version: '', runtimeExe: '', source: 'download', inheritPlugins: true })
const readyToCreate = computed(() => form.source === 'download' ? !!form.version : !!form.runtimeExe.trim())
watch(localVersions, list => {
  if (!list.some(r => r.version === form.version)) form.version = list[0]?.version || ''
}, { immediate: true })
async function createInstance() {
  if (busy.value) return
  const fromDownloads = form.source === 'download'
  if (fromDownloads && !form.version) return notify('还没有已下载版本，请先到「下载管理」获取官网最新版，或改用「选择程序」。', true)
  if (!fromDownloads && !form.runtimeExe.trim()) return notify('请先选择本机 DSH 主程序或官方安装包。', true)
  const inst = await act('create', () => call('create_instance', { input: { name: form.name, version: fromDownloads ? form.version : '', runtimeExe: fromDownloads ? '' : form.runtimeExe, source: fromDownloads ? 'download' : 'official-local', inheritPlugins: form.inheritPlugins } }), r => `实例「${r.name}」已安装`, { operation: 'create_instance', title: '正在安装实例…', detail: fromDownloads ? '正在准备已下载的官方 DSH，请稍候…' : '正在检查官方程序或安装包，请稍候…' })
  if (inst) { form.name = ''; form.runtimeExe = ''; go('home') }
}
async function pickRuntime() { try { const p = await call('pick_file', { title: '选择官方 DeepSeek Harness.exe 或官方安装包', filters: [['exe']] }); if (p) form.runtimeExe = p } catch (e) { notify(e.message, true) } }

// Detail / edit / logs
const detail = ref(null)
const editOpen = ref(false)
const confirmDelete = ref(false)
const editTarget = ref(null)
const edit = reactive({ name: '' })
const showLogs = ref(null)
const logText = ref('')
function openDetail(i) { detail.value = i; loadDetail(i.id) }
async function loadDetail(id) { try { detail.value = await call('get_instance', { id }) } catch { detail.value = null } }
function openEdit(i) { editTarget.value = i; edit.name = i.name; confirmDelete.value = false; editOpen.value = true }
async function saveEdit() {
  if (!edit.name.trim()) return notify('实例名称不能为空。', true)
  const r = await act('edit', () => call('update_instance', { id: editTarget.value.id, name: edit.name, workspace: editTarget.value.workspace }), '实例名称已更新', { operation: 'update_instance', title: '正在保存实例信息…', detail: '正在更新名称与目录记录。' })
  if (r) { editTarget.value = r; if (detail.value?.id === r.id) detail.value = r; editOpen.value = false }
}
async function removeFromEdit() {
  const i = editTarget.value
  if (!i || busy.value) return
  if (!confirmDelete.value) { confirmDelete.value = true; return }
  const r = await act('delete-' + i.id, () => call('delete_instance', { id: i.id }), r => r.message, { operation: 'delete_instance', title: '正在移入回收站…', detail: `正在移动「${i.name}」的实例文件夹，文件较多时请稍候…` })
  if (r) { if (detail.value?.id === i.id) detail.value = null; editOpen.value = false; confirmDelete.value = false; editTarget.value = null }
}
function relativePath(p) {
  if (!p || !detail.value?.storePath) return p || '—'
  const root = detail.value.storePath.replace(/\//g, '\\').replace(/\\+$/, '')
  const full = p.replace(/\//g, '\\')
  if (full.toLowerCase().startsWith((root + '\\').toLowerCase())) return full.slice(root.length + 1)
  if (full.toLowerCase() === root.toLowerCase()) return '.'
  return full
}
async function viewLogs(id, title) {
  showLogs.value = title; logText.value = '正在读取…'
  try { logText.value = await call('read_logs', { instanceId: id, lines: 300 }) || '（暂无日志）' } catch (e) { logText.value = e.message }
}
async function openFolder(id) { await act('open', () => call('open_instance_folder', { instanceId: id })) }

// Backups
const backupOpen = ref(false)
const backupForm = reactive({ instanceId: '', kind: 'full', note: '' })
async function loadBackups() { try { backups.value = await call('list_backups') } catch (e) { notify(e.message, true) } }
function openBackup(instanceId = '') { backupForm.instanceId = instanceId; backupForm.kind = 'full'; backupForm.note = ''; backupOpen.value = true }
async function createBackup() {
  if (!backupForm.instanceId) return notify('请先选择实例', true)
  const m = await act('backup', () => call('create_backup', { instanceId: backupForm.instanceId, kind: backupForm.kind, note: backupForm.note }), '备份完成', { operation: 'create_backup', title: '正在创建备份…', detail: '正在统计要备份的文件…' })
  if (m) { backupOpen.value = false; await loadBackups() }
}
async function restoreBackup(b) {
  if (!confirm(`恢复备份「${b.id}」到原实例？\n\n请先停止该实例。恢复前会自动再做一次安全备份；只恢复备份包里的配置、插件和所选数据，不改动共享的官方 DSH 程序。`)) return
  const r = await act('restore-' + b.id, () => call('restore_backup', { backupId: b.id, newInstance: false }), r => r.message, { operation: 'restore_backup', title: '正在恢复原实例…', detail: '正在检查和准备备份内容…' })
  if (r) { await loadBackups() }
}
async function restoreBackupAsNew(b) {
  if (!confirm(`把备份「${b.id}」恢复为全新的独立实例？\n\n原实例不需要存在，也不会被修改。新实例会复用本机官方 DSH 程序或下载管理中已安装的版本，不写入备份声明的原工作区。恢复后请检查旧插件的兼容性与登录状态。`)) return
  const r = await act('restore-new-' + b.id, () => call('restore_backup', { backupId: b.id, newInstance: true }), r => r.message, { operation: 'restore_backup', title: '正在恢复为新实例…', detail: '正在检查和准备备份内容…' })
  if (r) { await loadBackups(); go('home') }
}
async function removeBackup(b) {
  if (!confirm(`删除备份 ${b.id}？\n备份包与记录会移入数据目录的 trash，可从那里找回。`)) return
  await act('delbak-' + b.id, () => call('delete_backup', { backupId: b.id }), '备份已移入回收目录', { operation: 'delete_backup', title: '正在删除备份…', detail: '正在将备份包与记录移入回收目录，请稍候…' })
  await loadBackups()
}
async function exportBackup(b) { const p = await act('export-' + b.id, () => call('export_backup', { backupId: b.id }), p => p ? `已导出到 ${p}` : null, { operation: 'export_backup', title: '正在导出备份…', detail: '请选择保存位置；确认后复制备份文件，请保持窗口打开。' }); return p }
async function importBackup() {
  if (busy.value) return
  let src = ''
  busy.value = 'pick-import'
  try { src = await call('pick_file', { title: '导入备份包', filters: [['zip']] }) || '' } catch (e) { notify(e.message, true); return }
  finally { busy.value = '' }
  if (!src) return
  const m = await act('import', () => call('import_backup', { sourceZip: src }), r => `已导入：${r.instanceName} · ${kindNames[r.kind]}`, { operation: 'import_backup', title: '正在导入备份…', detail: '正在准备备份文件…' })
  if (m) await loadBackups()
}

// Download management: official GitHub version list + official CDN installer task
async function loadDownloads() {
  try { downloads.value = await call('list_downloads') } catch (e) { notify(e.message, true) }
}
async function loadLocalVersions() {
  try { localVersions.value = await call('list_downloaded_versions') } catch (e) { notify(e.message, true) }
}
async function loadLatest() {
  if (checking.value) return
  checking.value = true; latestError.value = ''
  try { latest.value = await call('get_latest_release') } catch (e) { latestError.value = e.message }
  finally { checking.value = false }
}
async function loadReleases() {
  if (releasesLoading.value) return
  releasesLoading.value = true; releasesError.value = ''
  try { releases.value = await call('list_github_releases') } catch (e) { releasesError.value = e.message }
  finally { releasesLoading.value = false }
}
async function loadDownloadsPage() { await loadDownloads(); await loadLocalVersions(); await loadReleases() }
async function loadCreateData() { await loadDownloads(); await loadLocalVersions() }
const latestTask = computed(() => downloads.value.find(t => ['queued', 'downloading', 'paused', 'verifying', 'failed'].includes(t.status)) || null)
const activeTask = computed(() => downloads.value.find(t => ['queued', 'downloading', 'verifying'].includes(t.status)) || null)
const latestReady = computed(() => localVersions.value.some(v => v.version === latest.value?.version))
const taskStatusNames = { queued: '即将开始', downloading: '正在下载', paused: '已暂停', verifying: '正在安装', downloaded: '已下载 · 已安装', failed: '下载中断' }
async function downloadLatest() { await act('latest-download', () => call('start_latest_download'), '已开始从 DeepSeek 官网获取最新版', { operation: 'start_latest_download', title: '正在连接官网…', detail: '正在提交下载任务，随后会在后台获取安装包。' }); await loadDownloadsPage() }
async function pumpActiveDownload() {
  if (!activeTask.value || busy.value) return
  try { await call('pump_download'); await loadDownloads() } catch { await loadDownloads() }
}
async function pauseTask(t) { await act('pause-' + t.id, () => call('pause_download', { id: t.id }), '已暂停，已下载的进度会保留。', { operation: 'pause_download', title: '正在暂停下载…', detail: '正在等待下载线程保存已接收的数据，请稍候…' }); await loadDownloads() }
async function resumeTask(t) { await act('resume-' + t.id, () => call('resume_download', { id: t.id }), '已继续下载，将从上次停下的位置接着获取。', { operation: 'resume_download', title: '正在继续下载…', detail: '正在恢复下载线程与已有进度…' }); await loadDownloads() }
async function deleteTask(t) { await act('discard-' + t.id, () => call('delete_download', { id: t.id }), '未完成的下载任务及临时数据已清除。', { operation: 'delete_download', title: '正在删除下载任务…', detail: '正在停止下载并清理临时数据，请稍候…' }); await loadDownloadsPage() }
async function openDownloadsFolder() { await act('open-downloads', () => call('open_instance_folder', { instanceId: 'downloads' })) }
async function openDownloadedVersion(version) { await act('open-version', () => call('open_instance_folder', { instanceId: 'download:' + version })) }
watch(() => downloads.value.map(t => `${t.id}:${t.status}`).join('|'), (_, old) => {
  if (page.value === 'create' || page.value === 'downloads') loadLocalVersions()
  if (old && !activeTask.value && downloads.value.some(t => t.status === 'done')) loadReleases()
})

// Settings
const settings = reactive({ dataRoot: '', args: '', stopTimeoutSeconds: 8 })
function resetSettings() { const c = dash.config; settings.dataRoot = c.dataRoot; settings.args = (c.launchArgs || []).join('\n'); settings.stopTimeoutSeconds = c.stopTimeoutSeconds }
async function saveSettings() {
  const next = { ...dash.config, args: undefined, launchArgs: settings.args.split(/\r?\n/).map(s => s.trim()).filter(Boolean), stopTimeoutSeconds: Number(settings.stopTimeoutSeconds) }
  delete next.args
  const c = await act('saveconfig', () => call('set_config', { next }), '设置已保存')
  if (c) resetSettings()
}
async function migrate() {
  if (!confirm(`把实例、版本、备份和日志从\n${dash.config.dataRoot}\n\n迁移到\n${settings.dataRoot}？\n\n迁移前请确保所有实例已停止。`)) return
  await act('migrate', () => call('migrate_storage', { newRoot: settings.dataRoot }), m => m, { operation: 'migrate_storage', title: '正在迁移存储…', detail: '正在检查并准备新的存储位置…' })
  await refresh(true)
}
async function pickRoot() { try { const p = await call('pick_folder', { title: '选择新的存储位置' }); if (p) settings.dataRoot = p } catch (e) { notify(e.message, true) } }
async function openData(kind = 'root') { await act('open', () => call('open_instance_folder', { instanceId: kind })) }

onMounted(async () => {
  try { unlistenProgress = await listen('task-progress', event => onTaskProgress(event.payload)) } catch (e) { notify('无法监听任务进度：' + (e?.message || e), true) }
  await refresh(); resetSettings(); loadBackups(); pollTimer = setInterval(async () => { await refresh(true); if (page.value === 'create') await loadDownloads() }, 2200)
  setInterval(pumpActiveDownload, 450)
})
onBeforeUnmount(() => { clearInterval(pollTimer); clearInterval(elapsedTimer); if (unlistenProgress) unlistenProgress() })
</script>

<template>
<div class="app">
  <aside class="side">
    <div class="brand"><img class="logo" src="./assets/qianmian-logo.png" alt="" /><div><b>千面 DSH</b><small>QIANMIAN LAUNCHER</small></div></div>
    <div class="nav-label">工作台</div>
    <nav class="nav">
      <button v-for="n in nav" :key="n.id" :class="{ on: page === n.id }" @click="go(n.id)"><span class="ico">{{ n.ico }}</span><span>{{ n.label }}</span></button>
    </nav>
    <div class="side-foot"><b>一机千面，互不打扰</b><p>每个实例都有自己的配置、会话与工作区。</p></div>
  </aside>
  <main class="main">
    <header class="top"><div class="crumb">工作台 <span>／</span> <b>{{ nav.find(n => n.id === page)?.label }}</b></div><div class="top-right"><span class="online-pill"><i class="dot"></i>启动器在线</span><span>v{{ dash.appVersion || '2.0.0' }}</span></div></header>
    <div class="scroll">
      <transition name="fade" mode="out-in"><div :key="page" class="page">

        <!-- 首页 -->
        <template v-if="page === 'home'">
          <div class="hero"><div><div class="eyebrow">DEEPSEEK HARNESS · LAUNCHER</div><h1>千面 DSH</h1><p class="sub">让每个实例，各得其所。独立的配置、数据和工作区，一台电脑也能拥有千种可能。</p></div><button class="btn primary lg" @click="go('create')">＋ 新建实例</button></div>
          <div class="summary"><div><span class="sum-ico">◈</span><div><b>{{ dash.instances.length }}</b><span>全部实例</span></div></div><div><span class="sum-ico" style="background:#e9f8f2">●</span><div><b>{{ dash.runningCount }}</b><span>正在运行</span></div></div><div><span class="sum-ico" style="background:#fff5df">▣</span><div><b>{{ backups.length }}</b><span>本地备份</span></div></div></div>
          <div v-if="loading" class="loading"><span class="spin">◌</span> 正在读取实例…</div>
          <div v-else-if="!dash.instances.length" class="empty"><img class="orb" src="./assets/qianmian-logo.png" alt="" /><h2>还没有实例，先安装一个吧</h2><p>安装可以不填名称。配置、会话、插件和工作区各自独立，官方程序由千面统一管理。</p><button class="btn primary lg" @click="go('create')">安装第一个实例</button></div>
          <div v-else><div class="section-title"><h2>我的实例</h2><span class="count">共 {{ dash.instances.length }} 个</span></div>
            <div class="cards"><article v-for="i in dash.instances" :key="i.id" class="card" :class="{ run: i.status === 'running' }">
              <div class="card-head"><div class="card-title"><span class="card-ico">◈</span><b>{{ i.name }}</b></div><span class="state-tag" :class="{ run: i.status === 'running', err: i.status === 'error' }">{{ statusNames[i.status] || i.status }}</span></div>
              <button type="button" class="path path-link" :title="'打开实例文件夹：' + i.storePath" @click="openFolder(i.id)"><span class="path-folder">▱</span><span class="path-text">{{ i.storePath }}</span><span class="path-open">打开 ↗</span></button>
              <div v-if="i.lastError" class="errbox">{{ i.lastError }}</div>
              <div class="tags"><span class="ver">DSH {{ i.version || '本地' }}</span><span>{{ i.pid ? 'PID ' + i.pid : '未占用端口' }}</span></div>
              <div class="actions">
                <button v-if="i.status === 'running'" class="btn primary sm" @click="stop(i)">■ 停止</button>
                <button v-else class="btn primary sm" @click="start(i)">▶ 启动</button>
                <button class="btn ghost sm" @click="openDetail(i)">详情</button>
                <button class="btn ghost sm" @click="openFolder(i.id)">打开文件夹</button>
                <button class="btn ghost sm" @click="openEdit(i)">编辑</button>
                <button class="btn ghost sm" :disabled="i.status === 'running'" title="复制配置、会话与插件，工作区为空白" @click="duplicate(i)">复制</button>
                <button class="btn ghost sm" @click="openBackup(i.id)">备份</button>
              </div>
            </article></div>
          </div>
        </template>

        <!-- 创建 -->
        <template v-else-if="page === 'create'">
          <div class="hero"><div><h1>安装新实例</h1><p class="sub">优先使用下载管理中的已下载版本，也可选择本机官方程序或安装包。</p></div></div>
          <div class="panel create-panel">
            <div class="field"><label>实例名称 <span class="optional">可不填</span></label><input class="input" v-model="form.name" maxlength="40" placeholder="可留空，留空后自动命名" @keyup.enter="createInstance"></div>
            <div class="field"><label>工作区</label><small style="margin-top:0;color:#526782">自动创建独立的 <b class="mono">workspace</b>，无需选择目录。</small></div>
            <div class="divider"></div>
            <div class="field"><label>安装来源</label>
              <div class="source-tabs">
                <button type="button" :class="{ on: form.source === 'download' }" @click="form.source = 'download'"><b>① 已下载版本 <em>推荐</em></b><span>从千面下载管理文件夹获取</span></button>
                <button type="button" :class="{ on: form.source === 'official-local' }" @click="form.source = 'official-local'"><b>② 选择程序</b><span>本机官方主程序或官方安装包</span></button>
              </div>
            </div>
            <template v-if="form.source === 'download'">
              <template v-if="localVersions.length">
                <div class="field local-field"><label>选择版本</label><div class="local-version-pick"><span class="ok-badge">✓ 已下载</span><select v-if="localVersions.length > 1" class="input" v-model="form.version"><option v-for="r in localVersions" :key="r.version" :value="r.version">DSH Desktop {{ r.version }} · {{ formatSize(r.size) }}</option></select><b v-else>DSH Desktop {{ localVersions[0].version }}</b><span class="local-meta">{{ formatSize(localVersions.find(r => r.version === form.version)?.size) }} · Windows x64 · 已安装</span></div><small class="hint">直接使用千面下载目录中的官方程序，不改动已有 DSH，无需再次联网。</small></div>
              </template>
              <div v-else class="local-empty"><span class="local-empty-ico">↓</span><div><b>还没有已下载版本</b><p>请前往「下载管理」获取官网最新版，或改用「② 选择程序」。</p><button type="button" class="btn soft sm" style="margin-top:10px" @click="go('downloads')">前往下载管理 →</button></div></div>
            </template>
            <template v-else-if="form.source === 'official-local'">
              <div class="field"><label>DSH 主程序或官方安装包</label><div class="inline"><input class="input" v-model="form.runtimeExe" placeholder="选择 DeepSeek Harness.exe（或官方 NSIS 安装包）"><button class="btn ghost" @click="pickRuntime">选择程序…</button></div><small>选择已安装的官方主程序会直接使用其官方目录；选择官方安装包会静默安装到千面下载管理文件夹，供后续实例复用。</small></div>
            </template>
            <div class="field"><label class="check-line"><input type="checkbox" v-model="form.inheritPlugins"> 继承本机官方 DSH 的插件与配置</label><small>开启后从本机官方 profiles/desktop 复制插件与配置；关闭则使用官方默认种子配置。每个实例仍拥有独立的会话与工作区。</small></div>
            <div class="warn">每个实例共享官方 DSH 程序，但拥有独立的配置、会话、插件与工作区；删除时只移走实例自己的数据。</div>
            <div class="row"><button class="btn primary lg" :disabled="!readyToCreate" @click="createInstance">{{ form.source === 'download' && !form.version ? '请先下载最新版' : '安装实例' }}</button><button class="btn ghost" @click="form.name='';form.runtimeExe=''">清空</button><button class="btn ghost" @click="go('downloads')">下载管理</button></div>
          </div>
        </template>

        <!-- 下载管理 -->
        <template v-else-if="page === 'downloads'">
          <div class="hero"><div><h1>下载管理</h1><p class="sub">从 GitHub Releases 列出官方 DSH 版本；已在千面下载文件夹安装的版本显示「已下载」，官网仅提供最新版 Windows 安装包。</p></div><div class="row"><button class="btn ghost" @click="openDownloadsFolder">打开下载文件夹 ↗</button><button class="btn soft" :disabled="releasesLoading" @click="loadDownloadsPage"><span v-if="releasesLoading" class="spin">◌</span> ↻ 刷新版本</button></div></div>
          <section class="official-card" aria-label="官方最新版安装包">
            <div class="official-head"><div class="official-brand"><span class="official-mark">DS</span><div><b>DeepSeek 官网 <span class="official-tag">官方源</span></b><small>下载到千面数据目录的 downloads 文件夹</small></div></div><button type="button" class="btn ghost sm" :disabled="checking" @click="loadLatest"><span v-if="checking" class="spin">◌</span>{{ checking ? '正在检查…' : '↻ 检查最新版' }}</button></div>
            <template v-if="latest">
              <div class="official-main"><div><div class="official-title">DSH Desktop {{ latest.version }} <span v-if="latestReady" class="pill ok">✓ 已下载</span><span v-else class="pill">最新版</span></div><div class="official-facts"><span>Windows x64</span><i></i><span>{{ formatSize(latest.size) }}</span><template v-if="latest.releaseDate"><i></i><span>更新于 {{ formatTime(latest.releaseDate) }}</span></template></div><div class="official-file"><span class="mono">{{ latest.fileName }}</span></div></div><div class="official-action"><button v-if="latestReady" class="btn done-btn sm" @click="openDownloadedVersion(latest.version)">✓ 已就绪 · 打开文件夹 ↗</button><button v-else class="btn primary" :disabled="activeTask" @click="downloadLatest">↓ 下载最新版</button></div></div>
            </template>
            <div v-else-if="checking" class="official-loading"><span class="spin">◌</span><span>正在检查官网最新版…</span></div>
            <div v-else class="official-offline">{{ latestError || '暂时无法获取官网最新版信息；已下载版本仍可正常使用。' }}</div>
            <div class="download-flow" v-if="latestTask">
              <div class="download-flow-head"><div><span class="download-kicker">下载任务</span><b>DSH Desktop {{ latestTask.version }}</b><span class="pill" :class="{ ok: latestTask.status === 'done', err: latestTask.status === 'failed', warn: latestTask.status === 'paused' }">{{ taskStatusNames[latestTask.status] || latestTask.status }}</span></div><div class="download-numbers"><b>{{ formatSize(latestTask.downloaded) }}</b><span>/ {{ formatSize(latestTask.total || latest.size) }}</span><span v-if="latestTask.speed" class="download-speed">{{ formatSize(latestTask.speed) }}/s</span></div></div>
              <div class="bar download-bar" :class="{ paused: latestTask.status === 'paused', failed: latestTask.status === 'failed' }"><i :style="{ width: (latestTask.total ? Math.min(100, latestTask.downloaded / latestTask.total * 100) : 0) + '%' }"></i></div>
              <div class="download-foot"><div class="download-note"><span v-if="latestTask.error" class="download-error">{{ latestTask.error }}</span><span v-else-if="latestTask.status === 'paused'">已暂停，可继续下载。</span><span v-else-if="latestTask.status === 'downloading'">可随时暂停，完成后自动安装到下载文件夹。</span><span v-else-if="latestTask.status === 'verifying'">正在安装官方程序…</span><span v-else-if="latestTask.status === 'queued'">正在连接官网…</span><span v-else-if="latestTask.status === 'failed'">下载失败，请重试。</span></div><div class="download-actions"><button v-if="latestTask.status === 'downloading' || latestTask.status === 'queued'" class="btn soft sm" @click="pauseTask(latestTask)">Ⅱ 暂停</button><button v-if="latestTask.status === 'paused'" class="btn primary sm" @click="resumeTask(latestTask)">▶ 继续</button><button v-if="latestTask.status === 'failed'" class="btn primary sm" @click="downloadLatest">↻ 重试</button><button v-if="['paused','failed','downloading','queued'].includes(latestTask.status)" class="btn ghost sm delete-download-btn" @click="deleteTask(latestTask)">{{ ['downloading','queued'].includes(latestTask.status) ? '取消并删除' : '删除任务' }}</button></div></div>
            </div>
            <div class="official-foot"><span>官方直连 · 安装完成后可用于创建实例</span><button type="button" class="link-btn" @click="openDownloadsFolder">打开下载文件夹 ↗</button></div>
          </section>

          <div class="section-title" style="margin-top:22px"><h2>GitHub 可下载版本</h2><span class="count">共 {{ releases.length }} 个版本 · 已下载 {{ localVersions.length }} 个</span></div>
          <div v-if="releasesError" class="official-error"><b>无法获取 GitHub 版本列表</b><span>{{ releasesError }}</span><button type="button" class="btn soft sm" @click="loadReleases">重试</button></div>
          <div v-else-if="releasesLoading && !releases.length" class="official-loading"><span class="spin">◌</span><span>正在读取 GitHub Releases…</span></div>
          <div v-else class="panel release-list">
            <div v-for="r in releases" :key="r.version" class="release-row">
              <div class="release-main"><b>DSH Desktop {{ r.version }}</b><span class="pill" v-if="r.latest">官网最新版</span><span class="pill" v-if="r.prerelease">预发布</span><span class="pill ok" v-if="r.downloaded">✓ 已下载</span><small>{{ r.tag }} · {{ formatTime(r.releaseDate) }}</small></div>
              <div class="actions"><button v-if="r.downloaded" class="btn soft sm" @click="openDownloadedVersion(r.version)">打开文件夹 ↗</button><button v-else-if="r.latest" class="btn primary sm" :disabled="activeTask" @click="downloadLatest">↓ 下载</button><span v-else class="muted">官网仅提供最新版安装包</span></div>
            </div>
          </div>
        </template>

        <!-- 备份 -->
        <template v-else-if="page === 'backups'">
          <div class="hero"><div><h1>备份管理</h1><p class="sub">给重要的会话和配置留一份安心。支持完整、配置、插件和工作区备份，可导出 ZIP、恢复到原实例，或把完整／配置／插件备份恢复成一台全新的独立实例。</p></div><div class="row"><button class="btn ghost" @click="importBackup">⇧ 导入 ZIP</button><button class="btn primary" @click="openBackup()">＋ 新建备份</button></div></div>
          <div v-if="!backups.length" class="empty"><div class="orb">▣</div><h2>还没有备份</h2><p>完整备份会保存配置、会话、插件数据与工作区文件；请先停止实例再备份。</p><button class="btn primary" @click="openBackup()">创建备份</button></div>
          <div v-else><div class="section-title"><h2>本地备份</h2><span class="count">{{ backups.length }} 份 · 保存在数据目录的 backups 中</span></div>
            <div v-for="b in backups" :key="b.id" class="panel backup-item"><div class="kind-ico">{{ b.kind === 'full' ? '▣' : b.kind === 'workspace' ? '📁' : b.kind === 'plugins' ? '🧩' : '⚙' }}</div><div class="grow"><div class="title-line">{{ b.instanceName }} <span class="pill">{{ kindNames[b.kind] || b.kind }}</span><span class="pill" v-if="b.version">{{ b.version }}</span></div><div class="meta">{{ formatSize(b.sizeBytes) }} · {{ formatTime(b.createdAt) }} · {{ b.note || '无备注' }}<br>{{ b.id }}</div></div><div class="actions"><button class="btn soft sm" @click="restoreBackup(b)">恢复</button><button class="btn ghost sm" :disabled="b.kind === 'workspace'" :title="b.kind === 'workspace' ? '工作区备份只能恢复到原实例' : '原实例可以不存在；复用官方程序，不修改原实例或原工作区'" @click="restoreBackupAsNew(b)">恢复为新实例</button><button class="btn ghost sm" @click="exportBackup(b)">导出</button><button class="btn danger sm" @click="removeBackup(b)">删除</button></div></div>
          </div>
        </template>

        <!-- 设置 -->
        <template v-else-if="page === 'settings'">
          <div class="hero"><div><h1>设置</h1><p class="sub">管理实例数据存放位置与 DSH 启动参数。版本列表来自 GitHub Releases，安装包来自 DeepSeek 官网。</p></div></div>
          <div class="panel" style="max-width:760px"><h3>存储位置</h3><p class="muted">实例、已安装版本、备份、下载与日志都存放在这里。更改位置会迁移整个数据目录。</p><div class="field" style="margin-top:13px"><div class="inline"><input class="input mono" v-model="settings.dataRoot"><button class="btn ghost" @click="pickRoot">浏览…</button><button class="btn soft" :disabled="settings.dataRoot === dash.config.dataRoot" @click="migrate">迁移到此位置</button></div><small>迁移前必须停止所有实例；新位置不能位于旧数据目录内部。启动器配置本身保留在用户本地配置目录。</small></div><div class="row"><button class="btn ghost sm" @click="openData('root')">打开数据目录</button><button class="btn ghost sm" @click="openData('launcher')">打开启动器配置目录</button></div></div>
          <div class="panel" style="max-width:760px"><h3>启动与停止</h3><div class="field" style="margin-top:13px"><label>附加启动参数（每行一个）</label><textarea class="input mono" rows="3" v-model="settings.args" placeholder="例如 --disable-gpu"></textarea><small>会传给每个实例的 DSH 程序；启动器始终自动注入独立的 DSH_HOME 与 --user-data-dir，并清理从父进程继承的管理环境变量。</small></div><div class="field" style="max-width:220px"><label>停止时等待正常退出的秒数（2–120）</label><input class="input" type="number" min="2" max="120" v-model.number="settings.stopTimeoutSeconds"></div><p class="muted">点击停止时先请求实例窗口正常关闭；超过等待时间仍未退出，只结束该实例的进程树，不会动其他实例。关闭启动器窗口也不会停止正在运行的实例。</p></div>
          <div class="row" style="max-width:760px"><button class="btn primary lg" @click="saveSettings">保存设置</button><button class="btn ghost" @click="resetSettings">撤销修改</button><span class="muted mono">配置文件：{{ dash.configFile }}</span></div>
        </template>

        <div v-if="false" :class="shortPath('') + titles.home"></div>
      </div></transition>
    </div>
  </main>

  <!-- 实例详情：只展示一次根目录，所有位置均表示为相对于它的路径 -->
  <div v-if="detail" class="modal-mask" @click.self="detail = null">
    <section class="modal wide detail-modal">
      <div class="modal-head"><div><h2>{{ detail.name }}</h2><p><span class="state-tag" :class="{ run: detail.status === 'running', err: detail.status === 'error' }">{{ statusNames[detail.status] || detail.status }}</span> <span class="detail-id">{{ detail.id }}</span></p></div><button class="x" @click="detail = null" aria-label="关闭详情">×</button></div>
      <div class="modal-body">
        <div class="detail-root">
          <div class="root-art" aria-hidden="true"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 7.5a2 2 0 0 1 2-2h4l2 2.5h7a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z"/></svg></div>
          <div class="root-info"><div class="root-label">实例文件夹 <span class="pill">{{ sourceNames[detail.source] || detail.source || '官方程序' }}</span></div><div class="mono root-value">{{ detail.storePath }}</div><small>配置、会话、插件与工作区都在这个文件夹里；DSH 主程序由千面下载目录或本机官方安装目录提供。下方只显示各自的位置，不再重复这段前缀。</small></div>
          <button class="btn primary sm root-open" @click="openFolder(detail.id)">打开文件夹 ↗</button>
        </div>
        <div class="detail-layout">
          <div class="location-panel">
            <div class="detail-subhead"><b>位置一览</b><span>相对实例文件夹</span></div>
            <div class="location-list">
              <div class="location-row"><span class="location-dot program">▶</span><div><small>DSH 主程序</small><b class="mono" :title="detail.runtimeExe">{{ relativePath(detail.runtimeExe) }}</b></div></div>
              <div class="location-row"><span class="location-dot workspace">◆</span><div><small>默认工作区</small><b class="mono" :title="detail.workspace">{{ relativePath(detail.workspace) }}</b></div></div>
              <div class="location-row"><span class="location-dot home">⌂</span><div><small>独立 DSH_HOME</small><b class="mono" :title="detail.configPath">{{ relativePath(detail.configPath) }}</b></div></div>
              <div class="location-row"><span class="location-dot data">▤</span><div><small>Electron 数据</small><b class="mono" :title="detail.dataPath">{{ relativePath(detail.dataPath) }}</b></div></div>
              <div class="location-row"><span class="location-dot plugins">✦</span><div><small>插件位置</small><b class="mono" :title="detail.pluginsPath">{{ relativePath(detail.pluginsPath) }}</b></div></div>
            </div>
          </div>
          <div class="detail-side">
            <div class="detail-subhead"><b>实例信息</b></div>
            <dl class="detail-facts"><dt>DSH 版本</dt><dd>{{ detail.version || '—' }}</dd><dt>最近启动</dt><dd>{{ formatTime(detail.lastStartedAt) }}</dd><dt>最近停止</dt><dd>{{ formatTime(detail.lastStoppedAt) }}</dd></dl>
            <div class="detail-path-note"><span>ⓘ</span><p>路径使用 <b>\</b> 分隔，均相对于左侧实例文件夹。将鼠标停在路径上可查看完整位置。</p></div>
          </div>
        </div>
        <div v-if="detail.lastError" class="errbox" style="margin-top:14px">{{ detail.lastError }}</div>
        <div class="detail-history"><div class="detail-subhead"><b>操作记录</b><span>最近 {{ detail.history?.length || 0 }} 条</span></div><div v-for="(h, n) in detail.history" :key="n" class="meta"><b style="color:#526782">{{ h.action }}</b> · {{ formatTime(h.at) }} · {{ h.note }}</div></div>
      </div>
      <div class="modal-foot"><button class="btn ghost sm" @click="viewLogs(detail.id, detail.name + ' · 运行日志')">查看运行日志</button><span class="spacer"></span><button class="btn ghost" @click="detail = null">关闭</button></div>
    </section>
  </div>

  <!-- 编辑：重命名、删除都收纳在这里；删除使用专门设计的回收站确认页。 -->
  <div v-if="editOpen && editTarget" class="modal-mask" @click.self="editOpen = false">
    <section class="modal edit-modal">
      <div class="modal-head"><div><h2>{{ confirmDelete ? '删除实例' : '编辑实例' }}</h2><p>{{ editTarget.name }} · {{ editTarget.id }}</p></div><button class="x" @click="editOpen = false" aria-label="关闭编辑">×</button></div>
      <div class="modal-body">
        <template v-if="!confirmDelete">
          <div class="field"><label>实例名称</label><input class="input" v-model="edit.name" maxlength="40" :disabled="editTarget.status === 'running'" @keyup.enter="saveEdit"><small v-if="editTarget.status === 'running'">实例正在运行，请先停止后再重命名或删除。</small><small v-else>只修改显示名称；实例文件夹和专属工作区保持在原位置。</small></div>
          <div class="edit-meta"><span>实例文件夹</span><b class="mono">{{ editTarget.storePath }}</b><span>DSH 版本</span><b>{{ editTarget.version || '—' }}</b></div>
          <div class="divider"></div>
          <div class="danger-zone"><div><h3>删除实例</h3><p>配置、会话、插件和其中的工作区会一起移入 Windows 回收站，不会影响其他实例和共享的官方程序。系统允许还原，因此请仍将它当作一次重要删除来确认。</p></div><button class="btn danger" :disabled="editTarget.status === 'running'" @click="removeFromEdit">删除…</button></div>
        </template>
        <div v-else class="delete-confirm">
          <div class="delete-visual" aria-hidden="true"><span class="delete-ring"></span><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M9 7V4.5h6V7M6.5 7l.9 12h9.2l.9-12M10 11v4.5M14 11v4.5"/></svg></div>
          <div class="delete-eyebrow">请确认这一次删除</div>
          <h3 class="delete-title">将「{{ editTarget.name }}」移入回收站？</h3>
          <p class="delete-lead">整个实例文件夹会离开千面，不再出现在实例列表中。它不会被直接永久删除，其他实例和你的下载文件夹不会受影响。</p>
          <div class="delete-scope"><div class="scope-head"><span>将一并移走</span><small>实例文件夹内</small></div><div class="scope-chips"><span>登录与配置</span><span>会话数据</span><span>插件</span><span>工作区文件</span></div></div>
          <div class="delete-reassure"><span class="reassure-icon">↺</span><div><b>后悔了还可以还原</b><p>确认后，整个文件夹会进入 <b>Windows 回收站</b>。只要没有清空回收站，就可以在系统回收站里将它还原。</p></div></div>
          <div v-if="busy.startsWith('delete-')" class="delete-busy" role="status"><span class="delete-spinner" aria-hidden="true"></span><div><b>正在盘点文件并移入回收站…</b><p>插件或工作区文件较多时，Windows 可能需要几分钟；进度与用时会在上方实时显示。</p></div></div>
        </div>
      </div>
      <div class="modal-foot">
        <template v-if="confirmDelete"><span class="delete-foot-note">移入回收站后，本列表将不再显示该实例</span><span class="spacer"></span><button class="btn ghost" :disabled="!!busy" @click="confirmDelete = false">先不删除</button><button class="btn danger-solid" :disabled="editTarget.status === 'running' || !!busy" @click="removeFromEdit">确认移入回收站</button></template>
        <template v-else><span class="spacer"></span><button class="btn ghost" @click="editOpen = false">取消</button><button class="btn primary" :disabled="editTarget.status === 'running' || !edit.name.trim()" @click="saveEdit">保存名称</button></template>
      </div>
    </section>
  </div>

  <!-- 新建备份 -->
  <div v-if="backupOpen" class="modal-mask" @click.self="backupOpen = false"><section class="modal"><div class="modal-head"><div><h2>新建备份</h2><p>备份保存在数据目录，可随时导出为 ZIP。</p></div><button class="x" @click="backupOpen = false">×</button></div><div class="modal-body"><div class="field"><label>选择实例</label><select class="input" v-model="backupForm.instanceId"><option value="" disabled>请选择…</option><option v-for="i in dash.instances" :key="i.id" :value="i.id" :disabled="i.status === 'running' && backupForm.kind === 'full'">{{ i.name }} {{ i.status === 'running' ? '（运行中，不可完整备份）' : '' }}</option></select></div><div class="choice"><button v-for="k in ['full','config','plugins','workspace']" :key="k" :class="{ on: backupForm.kind === k }" @click="backupForm.kind = k"><b>{{ kindNames[k] }}</b><span>{{ {full:'配置、会话、插件、工作区全都要',config:'DSH_HOME：登录、配置、会话',plugins:'已安装节点插件包与清单',workspace:'只备份工作区项目文件'}[k] }}</span></button></div><div v-if="backupForm.kind === 'full'" class="warn">完整备份包含工作区，体积可能较大。请先停止实例以得到一致快照；运行缓存、日志与进程锁不会被打包。</div><div class="field"><label>备注（可选）</label><input class="input" v-model="backupForm.note" maxlength="120" placeholder="例如：升级前留档"></div></div><div class="modal-foot"><button class="btn ghost" @click="backupOpen = false">取消</button><button class="btn primary" :disabled="!backupForm.instanceId" @click="createBackup">开始备份</button></div></section></div>

  <!-- 日志 -->
  <div v-if="showLogs" class="modal-mask" @click.self="showLogs = null"><section class="modal wide"><div class="modal-head"><div><h2>{{ showLogs }}</h2><p>最新 300 行 · 日志不离开本机</p></div><button class="x" @click="showLogs = null">×</button></div><div class="modal-body"><div class="logbox">{{ logText }}</div></div><div class="modal-foot"><button class="btn primary" @click="showLogs = null">关闭</button></div></section></div>

  <!-- 所有耗时操作共用：铺满窗口的后台任务进度反馈 -->
  <transition name="job-fade">
    <div v-if="job.active" class="job-layer" role="dialog" aria-modal="true" aria-labelledby="job-title" aria-describedby="job-detail">
      <section class="job-card">
        <div class="job-visual" aria-hidden="true"><i class="job-orbit"></i><span class="job-glyph">{{ job.operation === 'import_backup' ? '⇧' : job.operation === 'export_backup' ? '⇩' : job.operation === 'create_backup' ? '▣' : '↻' }}</span></div>
        <div class="job-kicker">千面 DSH · 本地任务</div>
        <h2 id="job-title">{{ job.title }}</h2>
        <p id="job-detail" class="job-detail" aria-live="polite">{{ job.detail }}</p>
        <div class="job-progress" :class="{ indeterminate: jobPercent === null }" role="progressbar" aria-label="任务进度" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="jobPercent ?? undefined">
          <i v-if="jobPercent !== null" :style="{ width: jobPercent + '%' }"></i><i v-else class="indeterminate"></i>
        </div>
        <div class="job-numbers"><b>{{ jobPercent === null ? '正在处理…' : jobPercent + '%' }}</b><span>已用时间 <time>{{ jobElapsed }}</time></span></div>
        <div class="job-tip"><i class="job-pulse" aria-hidden="true"></i><span>任务在后台执行；文件较多时需要一些时间，请保持窗口打开。</span></div>
      </section>
    </div>
  </transition>

  <transition name="toast"><div v-if="toast.text" class="toast" :class="{ bad: toast.bad }">{{ toast.text }}</div></transition>
</div>
</template>
