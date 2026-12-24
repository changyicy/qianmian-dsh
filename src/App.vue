<script setup>
import { ref, reactive, computed, onMounted, onBeforeUnmount } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

const page = ref('home')
const loading = ref(true)
// Resource keys currently running (for example "create", "delete-<id>", "start-<id>").
// There is deliberately no global busy gate: unrelated instances stay usable.
const busyKeys = reactive(new Set())
const dash = reactive({ appVersion: '', config: {}, instances: [], runningCount: 0, configFile: '' })
const backups = ref([])
const toast = reactive({ text: '', bad: false, timer: null })
// Active tasks are shown as compact, non-modal notices in the lower-right corner.
const tasks = ref([])
let taskSeq = 0
function isBusy(key) { return busyKeys.has(key) }
function taskPercent(t) { return t.percent === null ? null : Math.min(100, Math.max(0, Math.round(t.percent))) }
function taskElapsed(t) {
  const seconds = Math.max(0, Math.floor(((t.now || Date.now()) - t.startedAt) / 1000))
  return `${String(Math.floor(seconds / 60)).padStart(2, '0')}:${String(seconds % 60).padStart(2, '0')}`
}
let pollTimer = null
let elapsedTimer = null
let unlistenProgress = null

const nav = [
  { id: 'home', label: '实例首页', ico: '◈' },
  { id: 'create', label: '创建实例', ico: '＋' },
  { id: 'backups', label: '备份管理', ico: '▣' },
  { id: 'settings', label: '设置', ico: '⚙' },
]
const titles = { home: '让每个实例，各得其所。', create: '创建新实例', backups: '备份管理', settings: '设置' }
const kindNames = { full: '完整备份', config: '配置备份', plugins: '插件备份', workspace: '工作区备份' }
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
  if (id === 'settings') resetSettings()
  if (id === 'create' && !versionState.loaded && !versionState.loading) loadOfficialVersions()
}
function beginTask(operation, title, detail) {
  const id = ++taskSeq
  tasks.value.push({ id, operation, title: title || '正在处理…', detail: detail || '', percent: null, startedAt: Date.now(), now: Date.now() })
  if (!elapsedTimer) elapsedTimer = setInterval(() => {
    const now = Date.now()
    for (const task of tasks.value) task.now = now
  }, 250)
  return id
}
function endTask(id) {
  tasks.value = tasks.value.filter(t => t.id !== id)
  if (!tasks.value.length && elapsedTimer) { clearInterval(elapsedTimer); elapsedTimer = null }
}
function onTaskProgress(payload) {
  if (!payload) return
  // A backend command emits only its operation name. Update the newest matching notice;
  // other operations continue independently in their own notices.
  const matches = tasks.value.filter(t => t.operation === payload.operation)
  const task = matches[matches.length - 1]
  if (!task) return
  if (typeof payload.title === 'string' && payload.title) task.title = payload.title
  if (typeof payload.detail === 'string') task.detail = payload.detail
  if (typeof payload.percent === 'number' && Number.isFinite(payload.percent)) {
    const next = Math.min(100, Math.max(0, Math.round(payload.percent)))
    task.percent = task.percent === null ? next : Math.max(task.percent, next)
  }
  task.now = Date.now()
}
async function act(key, fn, ok, progress = null) {
  // Only the same resource key is guarded in the UI. Backend per-resource locks remain
  // authoritative and reject real conflicts without freezing unrelated controls.
  if (busyKeys.has(key)) return null
  busyKeys.add(key)
  const taskId = progress ? beginTask(progress.operation, progress.title, progress.detail) : null
  try {
    const r = await fn()
    if (ok) { const message = typeof ok === 'function' ? ok(r) : ok; if (message) notify(message) }
    await refresh(true)
    return r
  }
  catch (e) { notify(e.message || String(e), true); return null }
  finally {
    if (taskId !== null) endTask(taskId)
    busyKeys.delete(key)
  }
}
const start = (i) => act('start-' + i.id, () => call('start_instance', { id: i.id }), `「${i.name}」已启动`, { operation: 'start_instance', title: '正在启动实例…', detail: `正在准备「${i.name}」的运行环境…` })
const stop = (i) => act('stop-' + i.id, () => call('stop_instance', { id: i.id }), `「${i.name}」已停止`, { operation: 'stop_instance', title: '正在停止实例…', detail: `正在请求「${i.name}」保存数据并安全退出…` })
const duplicate = (i) => act('copy-' + i.id, () => call('duplicate_instance', { id: i.id }), r => `已创建「${r.name}」，程序、配置、会话与插件已复制，工作区是新的空白目录。`, { operation: 'duplicate_instance', title: '正在复制实例…', detail: `正在复制「${i.name}」的程序、配置与插件…` })
function formatSize(n) { if (!n) return '0 B'; if (n > 1073741824) return (n / 1073741824).toFixed(2) + ' GB'; if (n > 1048576) return (n / 1048576).toFixed(1) + ' MB'; if (n > 1024) return (n / 1024).toFixed(1) + ' KB'; return n + ' B' }
function formatTime(s) { if (!s) return '—'; const d = new Date(s); return isNaN(d) ? s : d.toLocaleString('zh-CN', { hour12: false }) }
function shortPath(p) { return p || '—' }
// Create — versions are listed only inside the wizard. The chosen release is downloaded
// and verified as part of installing this instance; there is no standalone download manager.
const form = reactive({ name: '', runtimeExe: '', source: 'download', dshVersion: '', inheritPlugins: true, copyCredentials: false, copyMemory: false })
const versionState = reactive({ versions: [], latestVersion: '', fetchedAt: '', warnings: [], loading: false, loaded: false, error: '' })
const readyToCreate = computed(() => form.source === 'download' ? !!form.dshVersion && !versionState.loading : !!form.runtimeExe.trim())
function recommendedVersion() { return versionState.latestVersion || versionState.versions[0]?.version || '' }
async function loadOfficialVersions(force = false) {
  if (busyKeys.has('official-versions')) return
  if (versionState.loaded && !force) return
  busyKeys.add('official-versions'); versionState.loading = true; versionState.error = ''
  try {
    const catalog = await call('list_official_versions')
    versionState.versions = Array.isArray(catalog.versions) ? catalog.versions : []
    versionState.latestVersion = catalog.latestVersion || ''
    versionState.fetchedAt = catalog.fetchedAt || ''
    versionState.warnings = Array.isArray(catalog.warnings) ? catalog.warnings : []
    versionState.loaded = true
    if (!versionState.versions.some(v => v.version === form.dshVersion)) form.dshVersion = recommendedVersion()
  } catch (e) {
    versionState.error = e.message || String(e)
  } finally {
    busyKeys.delete('official-versions'); versionState.loading = false
  }
}
function clearCreateForm() {
  form.name = ''; form.runtimeExe = ''; form.dshVersion = recommendedVersion(); form.inheritPlugins = true; form.copyCredentials = false; form.copyMemory = false
}
async function createInstance() {
  if (busyKeys.has('create')) return null
  const official = form.source === 'download'
  if (!official && !form.runtimeExe.trim()) return notify('请先选择本机 DSH 程序。', true)
  if (official && !form.dshVersion) return notify('请先等待版本列表加载，并选择一个要安装的官方版本。', true)
  const input = {
    name: form.name,
    version: official ? form.dshVersion : 'local',
    runtimeExe: official ? '' : form.runtimeExe,
    source: official ? 'download' : 'local',
    inheritPlugins: official ? false : form.inheritPlugins,
    copyCredentials: official ? false : form.inheritPlugins && form.copyCredentials,
    copyMemory: official ? false : form.inheritPlugins && form.copyMemory,
  }
  const inst = await act('create', () => call('create_instance', { input }), r => `实例「${r.name}」已安装，可在右下角任务提示查看结果。`, { operation: 'create_instance', title: '正在安装实例…', detail: official ? `正在准备 DSH ${form.dshVersion} 官方 Windows 安装包，请稍候…进度显示在右下角，期间可以继续使用千面。` : '正在检查本机 DSH 安装目录，请稍候…' })
  if (inst) { clearCreateForm(); go('home') }
}
async function pickRuntime() { try { const p = await call('pick_file', { title: '选择 DSH 运行时程序', filters: [['exe']] }); if (p) form.runtimeExe = p } catch (e) { notify(e.message, true) } }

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
  const r = await act('edit-' + editTarget.value.id, () => call('update_instance', { id: editTarget.value.id, name: edit.name, workspace: editTarget.value.workspace }), '实例名称已更新', { operation: 'update_instance', title: '正在保存实例信息…', detail: '正在更新名称与目录记录。' })
  if (r) { editTarget.value = r; if (detail.value?.id === r.id) detail.value = r; editOpen.value = false }
}
async function removeFromEdit() {
  const i = editTarget.value
  if (!i || isBusy('delete-' + i.id)) return
  if (!confirmDelete.value) { confirmDelete.value = true; return }
  // Close the confirmation immediately and hand the long operation to the compact task notice.
  // Deleting no longer covers the window or prevents working with other instances.
  const id = i.id, name = i.name
  editOpen.value = false; confirmDelete.value = false; editTarget.value = null
  const r = await act('delete-' + id, () => call('delete_instance', { id }), r => r.message, { operation: 'delete_instance', title: '正在移入回收站…', detail: `正在移动「${name}」的实例文件夹，右下角会持续显示进度。` })
  if (r && detail.value?.id === id) detail.value = null
}
async function repairInstance(i) {
  const r = await act('repair-' + i.id, () => call('repair_instance', { id: i.id }), r => `实例「${r.name}」已修复，已重新核对程序、目录与插件映射。`, { operation: 'repair_instance', title: '正在修复实例…', detail: `正在检查「${i.name}」的目录、程序与插件映射…` })
  if (r) { if (detail.value?.id === r.id) detail.value = r; if (editTarget.value?.id === r.id) editTarget.value = r }
  return r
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
  if (!confirm(`恢复备份「${b.id}」到原实例？\n\n请先停止该实例。恢复前会自动再做一次安全备份；只恢复备份包里的内容，实例自己的程序文件不受影响。`)) return
  const r = await act('restore-' + b.id, () => call('restore_backup', { backupId: b.id, newInstance: false }), r => r.message, { operation: 'restore_backup', title: '正在恢复原实例…', detail: '正在检查和准备备份内容…' })
  if (r) { await loadBackups() }
}
async function restoreBackupAsNew(b) {
  if (!confirm(`把备份「${b.id}」恢复为全新的独立实例？\n\n原实例不会被修改。启动器会把 DSH 程序复制到新实例自己的目录，不与其他实例共用可执行文件或资源，也不写入备份声明的原工作区。普通备份不含运行时，需要本机仍有同版本 DSH 运行时可供复制；内嵌兼容运行时的完整恢复包则直接随包安装。恢复后请检查旧插件的兼容性与登录状态。`)) return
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
  if (busyKeys.has('pick-import')) return
  let src = ''
  busyKeys.add('pick-import')
  try { src = await call('pick_file', { title: '导入备份包', filters: [['zip']] }) || '' } catch (e) { notify(e.message, true); return }
  finally { busyKeys.delete('pick-import') }
  if (!src) return
  const m = await act('import', () => call('import_backup', { sourceZip: src }), r => `已导入：${r.instanceName} · ${kindNames[r.kind]}`, { operation: 'import_backup', title: '正在导入备份…', detail: '正在准备备份文件…' })
  if (m) await loadBackups()
}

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
  await refresh(); resetSettings(); loadBackups(); pollTimer = setInterval(() => refresh(true), 2200)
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
          <div v-else-if="!dash.instances.length" class="empty"><img class="orb" src="./assets/qianmian-logo.png" alt="" /><h2>还没有实例，先安装一个吧</h2><p>安装可以不填名称。程序、插件、配置和工作区都会放在该实例自己的文件夹里。</p><button class="btn primary lg" @click="go('create')">安装第一个实例</button></div>
          <div v-else><div class="section-title"><h2>我的实例</h2><span class="count">共 {{ dash.instances.length }} 个</span></div>
            <div class="cards"><article v-for="i in dash.instances" :key="i.id" class="card" :class="{ run: i.status === 'running' }">
              <div class="card-head"><div class="card-title"><span class="card-ico">◈</span><b>{{ i.name }}</b></div><span class="state-tag" :class="{ run: i.status === 'running', err: i.status === 'error' }">{{ statusNames[i.status] || i.status }}</span></div>
              <button type="button" class="path path-link" :title="'打开实例文件夹：' + i.storePath" @click="openFolder(i.id)"><span class="path-folder">▱</span><span class="path-text">{{ i.storePath }}</span><span class="path-open">打开 ↗</span></button>
              <div v-if="i.lastError" class="errbox">{{ i.lastError }}</div>
              <div class="tags"><span class="ver">DSH {{ i.version || '本地' }}</span><span>{{ i.pid ? 'PID ' + i.pid : '未占用端口' }}</span></div>
              <div class="actions">
                <button v-if="i.status === 'running'" class="btn primary sm" :disabled="isBusy('stop-' + i.id) || isBusy('delete-' + i.id)" @click="stop(i)">■ 停止</button>
                <button v-else class="btn primary sm" :disabled="isBusy('start-' + i.id) || isBusy('delete-' + i.id)" @click="start(i)">▶ 启动</button>
                <button class="btn ghost sm" @click="openDetail(i)">详情</button>
                <button class="btn ghost sm" :disabled="isBusy('delete-' + i.id)" @click="openEdit(i)">编辑</button>
                <button class="btn ghost sm" :disabled="i.status === 'running' || isBusy('copy-' + i.id) || isBusy('delete-' + i.id)" title="复制程序、配置、会话与插件，工作区为空白" @click="duplicate(i)">复制</button>
                <button class="btn ghost sm" @click="openBackup(i.id)">备份</button>
                <!-- 打开文件夹入口合并到上方实例路径，最外层只保留五类操作。 -->
              </div>
            </article></div>
          </div>
        </template>

        <!-- 创建 -->
        <template v-else-if="page === 'create'">
          <div class="hero"><div><h1>安装新实例</h1><p class="sub">选择一个官方 DSH 版本或本机程序，按需获取并装入独立实例。</p></div></div>
          <div class="panel create-panel">
            <div class="field"><label>实例名称 <span class="optional">可不填</span></label><input class="input" v-model="form.name" maxlength="40" placeholder="留空将自动命名" @keyup.enter="createInstance"></div>
            <div class="field"><label>工作区</label><small style="margin-top:0;color:#526782">自动创建独立的 <b class="mono">workspace</b>，无需选择目录。</small></div>
            <div class="divider"></div>
            <div class="field"><label>安装来源</label>
              <div class="source-tabs">
                <button type="button" :class="{ on: form.source === 'download' }" @click="form.source = 'download'"><b>① 官方版本 <em>可选版本</em></b><span>从当前最新或历史 Windows 版本中选择，安装时才下载</span></button>
                <button type="button" :class="{ on: form.source === 'local' }" @click="form.source = 'local'"><b>② 选择本机程序</b><span>选择 DSH 程序或千面实例</span></button>
              </div>
            </div>
            <template v-if="form.source === 'download'">
              <div class="field">
                <div class="version-head"><label>官方 Windows 版本</label><span v-if="versionState.versions.length" class="version-count">共 {{ versionState.versions.length }} 个可选版本</span><button type="button" class="btn ghost sm" :disabled="isBusy('official-versions') || isBusy('create')" @click="loadOfficialVersions(true)">{{ isBusy('official-versions') ? '刷新中…' : '刷新版本列表' }}</button></div>
                <div v-if="versionState.loading && !versionState.versions.length" class="local-empty"><span class="local-empty-ico"><span class="spin">◌</span></span><div><b>正在读取官方版本列表…</b><p>正在核对 DeepSeek 官方更新源和历史版本索引，只保留可用的 Windows x64 版本。</p></div></div>
                <div v-else-if="versionState.error && !versionState.versions.length" class="local-empty version-error"><span class="local-empty-ico">!</span><div><b>暂时无法取得版本列表</b><p>{{ versionState.error }}</p><p>请检查网络后重试；列表不可用时不会开始下载。</p><button type="button" class="btn soft sm" :disabled="isBusy('official-versions')" @click="loadOfficialVersions(true)">重试</button></div></div>
                <template v-else>
                  <div class="version-list" role="radiogroup" aria-label="可安装的官方 DSH Windows 版本">
                    <button v-for="v in versionState.versions" :key="v.version" type="button" role="radio" :aria-checked="form.dshVersion === v.version" class="version-row" :class="{ on: form.dshVersion === v.version }" @click="form.dshVersion = v.version">
                      <span class="version-mark"><i></i></span>
                      <span class="version-main"><span class="version-name">DSH {{ v.version }} <em v-if="v.latest">当前最新</em><em v-else class="plain">{{ v.channel === 'stable' ? '稳定渠道' : v.channel === 'beta' ? '测试渠道' : v.channel === 'alpha' ? '早期渠道' : '历史版本' }}</em></span><small>{{ v.releaseDate || '发布日期未提供' }} · {{ v.source === 'official-feed' ? 'DeepSeek 官方更新源' : '官方 CDN 直链 · 社区归档' }}</small></span>
                      <span class="version-size">{{ formatSize(v.size) }}</span>
                    </button>
                  </div>
                  <div v-if="versionState.error" class="version-warning">刷新失败，当前显示上次加载的列表：{{ versionState.error }}</div>
                  <div v-if="versionState.warnings.length" class="version-warning"><span v-for="(w, idx) in versionState.warnings" :key="idx">{{ w }}</span></div>
                  <div v-if="form.dshVersion" class="version-chosen"><b>已选择 DSH {{ form.dshVersion }}</b><span>点击「安装实例」后才下载并校验；同版本已通过校验的缓存会自动复用。</span></div>
                </template>
                <small class="hint">当前最新版来自 DeepSeek 官方更新源；历史版本使用社区维护的索引，但仅接受指向 download.deepseek.com 的精确 Windows x64 安装包。文件先校验再解包到本实例自己的目录，不运行官方安装程序，也不会改动已有 DSH。</small>
              </div>
            </template>
            <template v-else>
              <div class="field"><label>DSH 主程序</label><div class="inline"><input class="input" v-model="form.runtimeExe" placeholder="选择 DSH 安装目录中的主程序（.exe）"><button class="btn ghost" @click="pickRuntime">选择程序…</button></div><small>只复制程序目录。选择本机官网 DSH 或千面实例时，可在下方明确选择是否继承插件与配置；会话、工作区和记忆库不会自动带入。</small></div>
              <div class="inherit-box">
                <div class="field"><label>本地程序导入方式</label>
                  <div class="choice inherit-modes">
                    <button type="button" :class="{ on: form.inheritPlugins }" @click="form.inheritPlugins = true"><b>继承插件与配置</b><span>适合继续使用已装好的 DSH；只复制插件包、插件设置与配置文件。</span></button>
                    <button type="button" :class="{ on: !form.inheritPlugins }" @click="form.inheritPlugins = false"><b>干净实例</b><span>只复制程序本身，不读取原程序的插件、配置、凭据或记忆数据。</span></button>
                  </div>
                </div>
                <div v-if="form.inheritPlugins" class="privacy-options">
                  <label class="privacy-option"><input type="checkbox" v-model="form.copyCredentials"><span><b>同时复制登录凭据</b><small>默认不复制。勾选后会把源 DSH 的登录凭据复制到新实例专属配置中，请仅在自己的可信程序上使用。</small></span></label>
                  <label class="privacy-option"><input type="checkbox" v-model="form.copyMemory"><span><b>同时复制记忆数据</b><small>默认不复制。勾选后源程序的私有记忆库会复制一份到新实例；之后各实例独立写入。</small></span></label>
                </div>
              </div>
            </template>
            <div class="warn">每个实例独立保存程序、配置、会话、插件与工作区；删除时仅移入 Windows 回收站。</div>
            <div class="row"><button class="btn primary lg" :disabled="!readyToCreate || isBusy('create')" @click="createInstance">{{ isBusy('create') ? '正在后台安装…' : '安装实例' }}</button><button class="btn ghost" @click="clearCreateForm">清空</button></div>
          </div>
        </template>

        <!-- 备份 -->
        <template v-else-if="page === 'backups'">
          <div class="hero"><div><h1>备份管理</h1><p class="sub">给重要的会话和配置留一份安心。支持完整、配置、插件和工作区备份，可导出 ZIP、恢复到原实例，或把完整／配置／插件备份恢复成一台全新的独立实例。</p></div><div class="row"><button class="btn ghost" @click="importBackup">⇧ 导入 ZIP</button><button class="btn primary" @click="openBackup()">＋ 新建备份</button></div></div>
          <div v-if="!backups.length" class="empty"><div class="orb">▣</div><h2>还没有备份</h2><p>完整备份会保存配置、会话、插件数据与工作区文件；请先停止实例再备份。</p><button class="btn primary" @click="openBackup()">创建备份</button></div>
          <div v-else><div class="section-title"><h2>本地备份</h2><span class="count">{{ backups.length }} 份 · 保存在数据目录的 backups 中</span></div>
            <div v-for="b in backups" :key="b.id" class="panel backup-item"><div class="kind-ico">{{ b.kind === 'full' ? '▣' : b.kind === 'workspace' ? '📁' : b.kind === 'plugins' ? '🧩' : '⚙' }}</div><div class="grow"><div class="title-line">{{ b.instanceName }} <span class="pill">{{ kindNames[b.kind] || b.kind }}</span><span class="pill" v-if="b.version">{{ b.version }}</span></div><div class="meta">{{ formatSize(b.sizeBytes) }} · {{ formatTime(b.createdAt) }} · {{ b.note || '无备注' }}<br>{{ b.id }}</div></div><div class="actions"><button class="btn soft sm" @click="restoreBackup(b)">恢复</button><button class="btn ghost sm" :disabled="b.kind === 'workspace'" :title="b.kind === 'workspace' ? '工作区备份只能恢复到原实例' : '原实例可以不存在；程序随实例独立安装，不修改原实例或原工作区'" @click="restoreBackupAsNew(b)">恢复为新实例</button><button class="btn ghost sm" @click="exportBackup(b)">导出</button><button class="btn danger sm" @click="removeBackup(b)">删除</button></div></div>
          </div>
        </template>

        <!-- 设置 -->
        <template v-else-if="page === 'settings'">
          <div class="hero"><div><h1>设置</h1><p class="sub">管理实例数据存放位置与 DSH 启动参数。所选官方版本只在创建实例时按需获取。</p></div></div>
          <div class="panel" style="max-width:760px"><h3>存储位置</h3><p class="muted">实例、备份与日志都存放在这里。更改位置会迁移整个数据目录。</p><div class="field" style="margin-top:13px"><div class="inline"><input class="input mono" v-model="settings.dataRoot"><button class="btn ghost" @click="pickRoot">浏览…</button><button class="btn soft" :disabled="settings.dataRoot === dash.config.dataRoot" @click="migrate">迁移到此位置</button></div><small>迁移前必须停止所有实例；新位置不能位于旧数据目录内部。启动器配置本身保留在用户本地配置目录。</small></div><div class="row"><button class="btn ghost sm" @click="openData('root')">打开数据目录</button><button class="btn ghost sm" @click="openData('launcher')">打开启动器配置目录</button></div></div>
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
          <div class="root-info"><div class="root-label">实例文件夹 <span class="pill">{{ detail.source === 'download' ? '官方版本' : '本机程序' }}</span></div><div class="mono root-value">{{ detail.storePath }}</div><small>程序、配置、插件与工作区都在这个文件夹里。下方只显示各自的位置，不再重复这段前缀。</small></div>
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
      <div class="modal-foot"><button class="btn ghost sm" :disabled="detail.status === 'running' || isBusy('repair-' + detail.id)" title="重建缺失的实例目录、私有记忆目录、插件映射与工作区登记；不会改会话或工作区文件" @click="repairInstance(detail)">{{ isBusy('repair-' + detail.id) ? '正在修复…' : '修复实例' }}</button><button class="btn ghost sm" @click="viewLogs(detail.id, detail.name + ' · 运行日志')">查看运行日志</button><span class="spacer"></span><button class="btn ghost" @click="detail = null">关闭</button></div>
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
          <div class="danger-zone"><div><h3>删除实例</h3><p>程序、配置、会话、插件和其中的工作区会一起移入 Windows 回收站，不会影响其他实例。系统允许还原，因此请仍将它当作一次重要删除来确认。</p></div><button class="btn danger" :disabled="editTarget.status === 'running'" @click="removeFromEdit">删除…</button></div>
        </template>
        <div v-else class="delete-confirm">
          <div class="delete-visual" aria-hidden="true"><span class="delete-ring"></span><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.55" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16M9 7V4.5h6V7M6.5 7l.9 12h9.2l.9-12M10 11v4.5M14 11v4.5"/></svg></div>
          <div class="delete-eyebrow">请确认这一次删除</div>
          <h3 class="delete-title">将「{{ editTarget.name }}」移入回收站？</h3>
          <p class="delete-lead">整个实例文件夹会离开千面，不再出现在实例列表中。它不会被直接永久删除，也不会影响其他实例。</p>
          <div class="delete-scope"><div class="scope-head"><span>将一并移走</span><small>实例文件夹内</small></div><div class="scope-chips"><span>DSH 程序</span><span>登录与配置</span><span>会话数据</span><span>插件</span><span>工作区文件</span></div></div>
          <div class="delete-reassure"><span class="reassure-icon">↺</span><div><b>后悔了还可以还原</b><p>确认后，整个文件夹会进入 <b>Windows 回收站</b>。只要没有清空回收站，就可以在系统回收站里将它还原。</p></div></div>
        </div>
      </div>
      <div class="modal-foot">
        <template v-if="confirmDelete"><span class="delete-foot-note">确认后立即关闭此窗口；删除在后台进行，右下角只显示一条轻量进度提示，你仍可操作其他实例</span><span class="spacer"></span><button class="btn ghost" :disabled="isBusy('delete-' + editTarget.id)" @click="confirmDelete = false">先不删除</button><button class="btn danger-solid" :disabled="editTarget.status === 'running' || isBusy('delete-' + editTarget.id)" @click="removeFromEdit">确认移入回收站</button></template>
        <template v-else><span class="spacer"></span><button class="btn ghost" @click="editOpen = false">取消</button><button class="btn primary" :disabled="editTarget.status === 'running' || !edit.name.trim()" @click="saveEdit">保存名称</button></template>
      </div>
    </section>
  </div>

  <!-- 新建备份 -->
  <div v-if="backupOpen" class="modal-mask" @click.self="backupOpen = false"><section class="modal"><div class="modal-head"><div><h2>新建备份</h2><p>备份保存在数据目录，可随时导出为 ZIP。</p></div><button class="x" @click="backupOpen = false">×</button></div><div class="modal-body"><div class="field"><label>选择实例</label><select class="input" v-model="backupForm.instanceId"><option value="" disabled>请选择…</option><option v-for="i in dash.instances" :key="i.id" :value="i.id" :disabled="i.status === 'running' && backupForm.kind === 'full'">{{ i.name }} {{ i.status === 'running' ? '（运行中，不可完整备份）' : '' }}</option></select></div><div class="choice"><button v-for="k in ['full','config','plugins','workspace']" :key="k" :class="{ on: backupForm.kind === k }" @click="backupForm.kind = k"><b>{{ kindNames[k] }}</b><span>{{ {full:'配置、会话、插件、工作区全都要',config:'DSH_HOME：登录、配置、会话',plugins:'已安装节点插件包与清单',workspace:'只备份工作区项目文件'}[k] }}</span></button></div><div v-if="backupForm.kind === 'full'" class="warn">完整备份包含工作区，体积可能较大。请先停止实例以得到一致快照；运行缓存、日志与进程锁不会被打包。</div><div class="field"><label>备注（可选）</label><input class="input" v-model="backupForm.note" maxlength="120" placeholder="例如：升级前留档"></div></div><div class="modal-foot"><button class="btn ghost" @click="backupOpen = false">取消</button><button class="btn primary" :disabled="!backupForm.instanceId" @click="createBackup">开始备份</button></div></section></div>

  <!-- 日志 -->
  <div v-if="showLogs" class="modal-mask" @click.self="showLogs = null"><section class="modal wide"><div class="modal-head"><div><h2>{{ showLogs }}</h2><p>最新 300 行 · 日志不离开本机</p></div><button class="x" @click="showLogs = null">×</button></div><div class="modal-body"><div class="logbox">{{ logText }}</div></div><div class="modal-foot"><button class="btn primary" @click="showLogs = null">关闭</button></div></section></div>

  <!-- 非阻塞任务提示：只占右下角一小块，不铺满窗口、不拦截其他实例的操作。 -->
  <aside v-if="tasks.length" class="task-dock" aria-label="后台任务提示" aria-live="polite">
    <transition-group name="task-list">
      <div v-for="t in tasks" :key="t.id" class="task-item" role="status">
        <span class="task-spinner" aria-hidden="true"></span>
        <div class="task-copy">
          <div class="task-line"><b>{{ t.title }}</b><span>{{ taskPercent(t) === null ? '处理中' : taskPercent(t) + '%' }}</span></div>
          <p>{{ t.detail }}</p>
          <div class="task-meter" :class="{ indeterminate: taskPercent(t) === null }" role="progressbar" aria-label="任务进度" aria-valuemin="0" aria-valuemax="100" :aria-valuenow="taskPercent(t) ?? undefined">
            <i v-if="taskPercent(t) !== null" :style="{ width: taskPercent(t) + '%' }"></i><i v-else></i>
          </div>
          <small>后台进行中 · 已用 {{ taskElapsed(t) }} · 可继续操作其他实例</small>
        </div>
      </div>
    </transition-group>
  </aside>

  <transition name="toast"><div v-if="toast.text" class="toast" :class="{ bad: toast.bad }">{{ toast.text }}</div></transition>
</div>
</template>
