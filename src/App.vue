<script setup>
import { ref, reactive, computed, onMounted, onBeforeUnmount } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'

const page = ref('home')
const loading = ref(true)
const busy = ref('')
const dash = reactive({ appVersion: '', config: {}, instances: [], runningCount: 0, configFile: '' })
const backups = ref([])
const releases = ref([])
const downloads = ref([])
const checking = ref(false)
const feedError = ref('')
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
  { id: 'backups', label: '备份管理', ico: '▣' },
  { id: 'downloads', label: '下载管理', ico: '↓' },
  { id: 'settings', label: '设置', ico: '⚙' },
]
const titles = { home: '让每个实例，各得其所。', create: '创建新实例', backups: '备份管理', downloads: '下载管理', settings: '设置' }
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
    if (page.value === 'downloads') downloads.value = await call('list_downloads')
  } catch (e) { if (!quiet) notify(e.message, true) }
  finally { loading.value = false }
}
function go(id) {
  page.value = id
  if (id === 'backups') loadBackups()
  if (id === 'downloads') { loadDownloads(); if (!releases.value.length && !feedError.value) loadReleases() }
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
function onBackupProgress(payload) {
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
  if (busy.value) return
  busy.value = key
  if (progress) beginJob(progress.operation, progress.title, progress.detail)
  try { const r = await fn(); if (ok) notify(typeof ok === 'function' ? ok(r) : ok); await refresh(true); return r }
  catch (e) { notify(e.message, true); return null }
  finally { if (progress) endJob(); busy.value = '' }
}
const start = (i) => act('start-' + i.id, () => call('start_instance', { id: i.id }), `「${i.name}」已启动`)
const stop = (i) => act('stop-' + i.id, () => call('stop_instance', { id: i.id }), `「${i.name}」已停止`)
const duplicate = (i) => act('copy-' + i.id, () => call('duplicate_instance', { id: i.id }), r => `已创建「${r.name}」，程序、配置、会话与插件已复制，工作区是新的空白目录。`)
async function remove(i) {
  if (!confirm(`删除实例「${i.name}」？\n\n整个 versions\\${i.id} 目录（含程序、配置、会话、插件和其中的工作区文件）会移入启动器的回收目录 trash，不会影响其他实例。`)) return
  await act('delete-' + i.id, () => call('delete_instance', { id: i.id }), r => r.message)
}
function formatSize(n) { if (!n) return '0 B'; if (n > 1073741824) return (n / 1073741824).toFixed(2) + ' GB'; if (n > 1048576) return (n / 1048576).toFixed(1) + ' MB'; if (n > 1024) return (n / 1024).toFixed(1) + ' KB'; return n + ' B' }
function formatTime(s) { if (!s) return '—'; const d = new Date(s); return isNaN(d) ? s : d.toLocaleString('zh-CN', { hour12: false }) }
function shortPath(p) { return p || '—' }
// Create
const form = reactive({ name: '', version: 'local', runtimeExe: '', source: 'local', advanced: false })
async function createInstance() {
  const inst = await act('create', () => call('create_instance', { input: { name: form.name, version: form.version, runtimeExe: form.runtimeExe, source: form.source } }), r => `实例「${r.name}」已安装`)
  if (inst) { form.name = ''; go('home') }
}
async function pickRuntime() { try { const p = await call('pick_file', { title: '选择 DSH 运行时程序', filters: [['exe']] }); if (p) form.runtimeExe = p } catch (e) { notify(e.message, true) } }

// Detail / edit / logs
const detail = ref(null)
const editing = ref(false)
const edit = reactive({ name: '' })
const showLogs = ref(null)
const logText = ref('')
function openDetail(i) { detail.value = i; editing.value = false; loadDetail(i.id) }
async function loadDetail(id) { try { detail.value = await call('get_instance', { id }) } catch { detail.value = null } }
function beginEdit() { edit.name = detail.value.name; editing.value = true }
async function saveEdit() {
  const r = await act('edit', () => call('update_instance', { id: detail.value.id, name: edit.name }), '实例名称已更新')
  if (r) { detail.value = r; editing.value = false }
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
  if (!confirm(`把备份「${b.id}」恢复为全新的独立实例？\n\n原实例不需要存在，也不会被修改。恢复包若内嵌运行时，会随实例一起安装在启动器自己的数据目录，不写入备份声明的原工作区。恢复后请检查旧插件的兼容性与登录状态。`)) return
  const r = await act('restore-new-' + b.id, () => call('restore_backup', { backupId: b.id, newInstance: true }), r => r.message, { operation: 'restore_backup', title: '正在恢复为新实例…', detail: '正在检查和准备备份内容…' })
  if (r) { await loadBackups(); go('home') }
}
async function removeBackup(b) {
  if (!confirm(`删除备份 ${b.id}？\n备份包与记录会移入数据目录的 trash，可从那里找回。`)) return
  await act('delbak-' + b.id, () => call('delete_backup', { backupId: b.id }), '备份已移入回收目录')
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

// Downloads
async function loadDownloads() { try { downloads.value = await call('list_downloads') } catch (e) { notify(e.message, true) } }
async function loadReleases() {
  if (checking.value) return
  checking.value = true; feedError.value = ''
  try { releases.value = await call('check_releases') } catch (e) { releases.value = []; feedError.value = e.message }
  finally { checking.value = false }
}
async function downloadRelease(r) { const t = await act('dl', () => call('start_download', { release: r }), '已开始下载，完成后会自动校验 SHA-512'); if (t) loadDownloads() }
async function installTask(t) { const msg = await act('install', () => call('install_downloaded', { taskId: t.id }), m => m); await refresh(true) }

// Settings
const settings = reactive({ dataRoot: '', downloadFeed: '', channel: 'stable', args: '', stopTimeoutSeconds: 8 })
function resetSettings() { const c = dash.config; settings.dataRoot = c.dataRoot; settings.downloadFeed = c.downloadFeed; settings.channel = c.channel; settings.args = (c.launchArgs || []).join('\n'); settings.stopTimeoutSeconds = c.stopTimeoutSeconds }
async function saveSettings() {
  const next = { ...dash.config, downloadFeed: settings.downloadFeed, channel: settings.channel, args: undefined, launchArgs: settings.args.split(/\r?\n/).map(s => s.trim()).filter(Boolean), stopTimeoutSeconds: Number(settings.stopTimeoutSeconds) }
  delete next.args
  const c = await act('saveconfig', () => call('set_config', { next }), '设置已保存')
  if (c) resetSettings()
}
async function migrate() {
  if (!confirm(`把实例、版本、备份和日志从\n${dash.config.dataRoot}\n\n迁移到\n${settings.dataRoot}？\n\n迁移前请确保所有实例已停止。`)) return
  await act('migrate', () => call('migrate_storage', { newRoot: settings.dataRoot }), m => m)
  await refresh(true)
}
async function pickRoot() { try { const p = await call('pick_folder', { title: '选择新的存储位置' }); if (p) settings.dataRoot = p } catch (e) { notify(e.message, true) } }
async function openData(kind = 'root') { await act('open', () => call('open_instance_folder', { instanceId: kind })) }

onMounted(async () => {
  try { unlistenProgress = await listen('backup-progress', event => onBackupProgress(event.payload)) } catch (e) { notify('无法监听备份进度：' + (e?.message || e), true) }
  await refresh(); resetSettings(); loadBackups(); pollTimer = setInterval(async () => { await refresh(true); if (page.value === 'downloads') await loadDownloads() }, 2200)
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
    <header class="top"><div class="crumb">工作台 <span>／</span> <b>{{ nav.find(n => n.id === page)?.label }}</b></div><div class="top-right"><span class="online-pill"><i class="dot"></i>启动器在线</span><span>v{{ dash.appVersion || '3.0.1' }}</span></div></header>
    <div class="scroll">
      <transition name="fade" mode="out-in"><div :key="page" class="page">

        <!-- 首页 -->
        <template v-if="page === 'home'">
          <div class="hero"><div><div class="eyebrow">DEEPSEEK HARNESS · LAUNCHER</div><h1>千面 DSH</h1><p class="sub">让每个实例，各得其所。独立的配置、数据和工作区，一台电脑也能拥有千种可能。</p></div><button class="btn primary lg" @click="go('create')">＋ 新建实例</button></div>
          <div class="summary"><div><span class="sum-ico">◈</span><div><b>{{ dash.instances.length }}</b><span>全部实例</span></div></div><div><span class="sum-ico" style="background:#e9f8f2">●</span><div><b>{{ dash.runningCount }}</b><span>正在运行</span></div></div><div><span class="sum-ico" style="background:#fff5df">▣</span><div><b>{{ backups.length }}</b><span>本地备份</span></div></div></div>
          <div v-if="loading" class="loading"><span class="spin">◌</span> 正在读取实例…</div>
          <div v-else-if="!dash.instances.length" class="empty"><img class="orb" src="./assets/qianmian-logo.png" alt="" /><h2>还没有实例，先安装一个吧</h2><p>起个名字就能一键安装。程序、插件、配置和工作区都会放在该实例自己的文件夹里。</p><button class="btn primary lg" @click="go('create')">安装第一个实例</button></div>
          <div v-else><div class="section-title"><h2>我的实例</h2><span class="count">共 {{ dash.instances.length }} 个</span></div>
            <div class="cards"><article v-for="i in dash.instances" :key="i.id" class="card" :class="{ run: i.status === 'running' }">
              <div class="card-head"><div class="card-title"><span class="card-ico">◈</span><b>{{ i.name }}</b></div><span class="state-tag" :class="{ run: i.status === 'running', err: i.status === 'error' }">{{ statusNames[i.status] || i.status }}</span></div>
              <div class="path" :title="i.workspace">📁 {{ i.workspace }}</div>
              <div v-if="i.lastError" class="errbox">{{ i.lastError }}</div>
              <div class="tags"><span class="ver">DSH {{ i.version || '本地' }}</span><span>{{ i.pid ? 'PID ' + i.pid : '未占用端口' }}</span></div>
              <div class="actions">
                <button v-if="i.status === 'running'" class="btn soft sm" :disabled="!!busy" @click="stop(i)">{{ busy === 'stop-' + i.id ? '停止中…' : '■ 停止' }}</button>
                <button v-else class="btn primary sm" :disabled="!!busy" @click="start(i)">{{ busy === 'start-' + i.id ? '启动中…' : '▶ 启动' }}</button>
                <button class="btn ghost sm" @click="openDetail(i)">详情</button>
                <button class="btn ghost sm" :disabled="!!busy || i.status === 'running'" title="复制程序、配置、会话与插件，工作区为空白" @click="duplicate(i)">复制</button>
                <button class="btn ghost sm" @click="openBackup(i.id)">备份</button>
                <button class="btn danger sm" :disabled="!!busy || i.status === 'running'" @click="remove(i)">删除</button>
              </div>
            </article></div>
          </div>
        </template>

        <!-- 创建 -->
        <template v-else-if="page === 'create'">
          <div class="hero"><div><h1>安装新实例</h1><p class="sub">起个名字，选好本机的 DSH 程序，剩下的交给千面。首次启动会是全新的 DSH，需要单独配置登录与插件。</p></div></div>
          <div class="panel" style="max-width:680px">
            <div class="field"><label>实例名称</label><input class="input" v-model="form.name" maxlength="40" placeholder="例如：写作助手" @keyup.enter="createInstance"></div>
            <div class="field"><label>专属工作区</label><small style="margin-top:0;color:#526782">自动创建在实例目录的 <b class="mono">workspace</b> 中。每个实例各用各的，不需要选择外部目录。</small></div>
            <div class="divider"></div>
            <div class="field"><label>DSH 安装来源（本机完整安装包的主程序）</label><div class="inline"><input class="input" v-model="form.runtimeExe" placeholder="例如 C:\Program Files\DeepSeek Harness\DeepSeek Harness.exe"><button class="btn ghost" @click="pickRuntime">选择程序…</button></div><small>启动器会把该程序的完整安装目录复制到本实例自己的文件夹，并自动建立 plugins、workspace 和 config。复制完成后新实例不再依赖源安装；源 DSH 不会被改动。</small></div>
            <div class="field"><label>版本标记</label><input class="input" v-model="form.version" placeholder="例如 0.3.0-rc.4 或 local"></div>
            <div class="warn">安装后所有数据都在实例自己的目录中：程序、插件、配置、会话和项目文件互不共享。完整复制需要一点时间，请耐心等待。</div>
            <div class="row"><button class="btn primary lg" :disabled="!!busy || !form.name.trim()" @click="createInstance">{{ busy === 'create' ? '正在复制安装…' : '一键安装实例' }}</button><button class="btn ghost" @click="form.name='';form.runtimeExe=''">清空</button></div>
          </div>
        </template>

        <!-- 备份 -->
        <template v-else-if="page === 'backups'">
          <div class="hero"><div><h1>备份管理</h1><p class="sub">给重要的会话和配置留一份安心。支持完整、配置、插件和工作区备份，可导出 ZIP、恢复到原实例，或把完整／配置／插件备份恢复成一台全新的独立实例。</p></div><div class="row"><button class="btn ghost" :disabled="!!busy" @click="importBackup">⇧ 导入 ZIP</button><button class="btn primary" @click="openBackup()">＋ 新建备份</button></div></div>
          <div v-if="!backups.length" class="empty"><div class="orb">▣</div><h2>还没有备份</h2><p>完整备份会保存配置、会话、插件数据与工作区文件；请先停止实例再备份。</p><button class="btn primary" @click="openBackup()">创建备份</button></div>
          <div v-else><div class="section-title"><h2>本地备份</h2><span class="count">{{ backups.length }} 份 · 保存在数据目录的 backups 中</span></div>
            <div v-for="b in backups" :key="b.id" class="panel backup-item"><div class="kind-ico">{{ b.kind === 'full' ? '▣' : b.kind === 'workspace' ? '📁' : b.kind === 'plugins' ? '🧩' : '⚙' }}</div><div class="grow"><div class="title-line">{{ b.instanceName }} <span class="pill">{{ kindNames[b.kind] || b.kind }}</span><span class="pill" v-if="b.version">{{ b.version }}</span></div><div class="meta">{{ formatSize(b.sizeBytes) }} · {{ formatTime(b.createdAt) }} · {{ b.note || '无备注' }}<br>{{ b.id }}</div></div><div class="actions"><button class="btn soft sm" :disabled="!!busy" @click="restoreBackup(b)">恢复</button><button class="btn ghost sm" :disabled="!!busy || b.kind === 'workspace'" :title="b.kind === 'workspace' ? '工作区备份只能恢复到原实例' : '原实例可以不存在；程序随实例独立安装，不修改原实例或原工作区'" @click="restoreBackupAsNew(b)">{{ busy === 'restore-new-' + b.id ? '恢复中…' : '恢复为新实例' }}</button><button class="btn ghost sm" :disabled="!!busy" @click="exportBackup(b)">导出</button><button class="btn danger sm" :disabled="!!busy" @click="removeBackup(b)">删除</button></div></div>
          </div>
        </template>

        <!-- 下载 -->
        <template v-else-if="page === 'downloads'">
          <div class="hero"><div><h1>下载管理</h1><p class="sub">从 DSH 官方更新源检查、下载并校验版本。当前通道：{{ dash.config.channel || 'stable' }}；只展示更新源实际发布的版本。</p></div><button class="btn ghost" :disabled="checking" @click="loadReleases"><span v-if="checking" class="spin">◌</span> {{ checking ? '正在检查…' : '↻ 检查更新' }}</button></div>
          <div v-if="feedError" class="warn">{{ feedError }}<br>请在「设置」中检查更新源与通道名。</div>
          <div v-if="checking && !releases.length" class="panel muted"><span class="spin">◌</span> 正在读取 {{ dash.config.downloadFeed }}{{ dash.config.channel }}.yml …</div>
          <div v-if="releases.length" class="section-title"><h2>可用版本</h2><span class="count">来自官方更新源</span></div>
          <div v-for="r in releases" :key="r.version" class="panel backup-item"><div class="kind-ico">↓</div><div class="grow"><div class="title-line">DeepSeek Harness {{ r.version }} <span class="pill">{{ r.channel }}</span></div><div class="meta">{{ formatSize(r.size) }} · 发布 {{ r.releaseDate ? formatTime(r.releaseDate) : '—' }}<br>SHA-512 {{ r.sha512.slice(0, 32) }}…</div></div><button class="btn primary sm" :disabled="!!busy || downloads.some(t => t.version === r.version && ['queued','downloading','verifying','downloaded'].includes(t.status))" @click="downloadRelease(r)">下载安装包</button></div>
          <div v-if="!checking && !releases.length && !feedError" class="muted" style="padding:8px 2px">点击右上角「检查更新」获取版本信息。</div>
          <template v-if="downloads.length"><div class="section-title" style="margin-top:26px"><h2>下载任务</h2><span class="count">{{ downloads.length }} 个</span></div>
            <div v-for="t in downloads" :key="t.id" class="panel"><div class="task"><div class="task-head"><b>DeepSeek Harness {{ t.version }} <span class="pill">{{ {queued:'排队中',downloading:'下载中',verifying:'校验中',downloaded:'已下载 · 校验通过',failed:'失败',installed:'已安装'}[t.status] || t.status }}</span></b><span class="muted">{{ formatSize(t.downloaded) }} / {{ formatSize(t.total) }} <span v-if="t.speed">· {{ formatSize(t.speed) }}/s</span></span></div><div class="bar"><i :style="{ width: (t.total ? Math.min(100, t.downloaded / t.total * 100) : 0) + '%' }"></i></div><div class="task-foot"><span v-if="t.error" style="color:#c45151">{{ t.error }}</span><span v-else class="mono">{{ t.savedPath || '等待分配文件…' }}</span><button v-if="t.status === 'downloaded'" class="btn primary sm" :disabled="!!busy" @click="installTask(t)">静默安装</button></div></div></div>
          </template>
          <div class="panel muted" style="margin-top:22px"><h3 style="color:#41546f">关于安装与导入</h3>下载的安装包保存在数据目录的 downloads 中，只有 SHA-512 与官方清单一致才标记为通过。静默安装适配 NSIS 的 /S /D 参数；若该安装包不支持，会自动报告失败而不会改动已安装版本。旧版本会保留在 versions 下。也可以直接在「创建实例」里指定本机已安装的 DeepSeek Harness 主程序。</div>
        </template>

        <!-- 设置 -->
        <template v-else-if="page === 'settings'">
          <div class="hero"><div><h1>设置</h1><p class="sub">管理实例数据存放位置、DSH 启动参数与版本更新源。</p></div></div>
          <div class="panel" style="max-width:760px"><h3>存储位置</h3><p class="muted">实例、已安装版本、备份、下载与日志都存放在这里。更改位置会迁移整个数据目录。</p><div class="field" style="margin-top:13px"><div class="inline"><input class="input mono" v-model="settings.dataRoot"><button class="btn ghost" @click="pickRoot">浏览…</button><button class="btn soft" :disabled="!!busy || settings.dataRoot === dash.config.dataRoot" @click="migrate">{{ busy === 'migrate' ? '迁移中…' : '迁移到此位置' }}</button></div><small>迁移前必须停止所有实例；新位置不能位于旧数据目录内部。启动器配置本身保留在用户本地配置目录。</small></div><div class="row"><button class="btn ghost sm" @click="openData('root')">打开数据目录</button><button class="btn ghost sm" @click="openData('launcher')">打开启动器配置目录</button></div></div>
          <div class="panel" style="max-width:760px"><h3>启动与停止</h3><div class="field" style="margin-top:13px"><label>附加启动参数（每行一个）</label><textarea class="input mono" rows="3" v-model="settings.args" placeholder="例如 --disable-gpu"></textarea><small>会传给每个实例的 DSH 程序；启动器始终自动注入独立的 DSH_HOME 与 --user-data-dir，并清理从父进程继承的管理环境变量。</small></div><div class="field" style="max-width:220px"><label>停止时等待正常退出的秒数（2–120）</label><input class="input" type="number" min="2" max="120" v-model.number="settings.stopTimeoutSeconds"></div><p class="muted">点击停止时先请求实例窗口正常关闭；超过等待时间仍未退出，只结束该实例的进程树，不会动其他实例。关闭启动器窗口也不会停止正在运行的实例。</p></div>
          <div class="panel" style="max-width:760px"><h3>版本更新源</h3><div class="field" style="margin-top:13px"><label>更新源基础地址（HTTPS）</label><input class="input mono" v-model="settings.downloadFeed" placeholder="https://download.deepseek.com/dsh-desk/feeds/win-x64/"><small>启动器请求「基础地址/通道.yml」，读取版本、安装包地址和 SHA-512；不伪造其他历史版本。</small></div><div class="field" style="max-width:260px"><label>通道</label><input class="input" v-model="settings.channel" placeholder="stable"></div></div>
          <div class="row" style="max-width:760px"><button class="btn primary lg" :disabled="!!busy" @click="saveSettings">{{ busy === 'saveconfig' ? '保存中…' : '保存设置' }}</button><button class="btn ghost" @click="resetSettings">撤销修改</button><span class="muted mono">配置文件：{{ dash.configFile }}</span></div>
        </template>

        <div v-if="false" :class="shortPath('') + titles.home"></div>
      </div></transition>
    </div>
  </main>

  <!-- 实例详情 -->
  <div v-if="detail" class="modal-mask" @click.self="detail = null"><section class="modal wide"><div class="modal-head"><div><h2>{{ detail.name }}</h2><p>{{ statusNames[detail.status] || detail.status }} · {{ detail.id }}</p></div><button class="x" @click="detail = null">×</button></div><div class="modal-body">
    <template v-if="!editing"><dl class="kv"><dt>DSH 版本</dt><dd>{{ detail.version || '—' }}</dd><dt>运行时</dt><dd class="mono">{{ detail.runtimeExe }}</dd><dt>默认工作区</dt><dd class="mono">{{ detail.workspace }}</dd><dt>实例目录</dt><dd class="mono">{{ detail.storePath }}</dd><dt>独立 DSH_HOME</dt><dd class="mono">{{ detail.configPath }}</dd><dt>Electron 数据</dt><dd class="mono">{{ detail.dataPath }}</dd><dt>插件位置</dt><dd class="mono">{{ detail.pluginsPath }}</dd><dt>最近启动</dt><dd>{{ formatTime(detail.lastStartedAt) }}</dd><dt>最近停止</dt><dd>{{ formatTime(detail.lastStoppedAt) }}</dd></dl><div v-if="detail.lastError" class="errbox" style="margin-top:14px">{{ detail.lastError }}</div><div class="divider"></div><div class="section-title"><h2 style="font-size:14px">操作记录</h2><span class="count">最近 {{ detail.history?.length || 0 }} 条</span></div><div v-for="(h, n) in detail.history" :key="n" class="meta"><b style="color:#526782">{{ h.action }}</b> · {{ formatTime(h.at) }} · {{ h.note }}</div></template>
    <template v-else><div class="field"><label>实例名称</label><input class="input" v-model="edit.name" maxlength="40"></div><div class="field"><label>专属工作区</label><div class="input mono" style="background:#f6f9fd">{{ detail.workspace }}</div><small>工作区固定在这个实例的文件夹里，名称之外的目录结构不会被修改。改名前需要先停止实例。</small></div></template>
  </div><div class="modal-foot"><button class="btn ghost sm" @click="openFolder(detail.id)">打开实例目录</button><button class="btn ghost sm" @click="viewLogs(detail.id, detail.name + ' · 运行日志')">查看日志</button><span class="spacer"></span><template v-if="!editing"><button class="btn ghost" @click="beginEdit">编辑信息</button><button class="btn ghost" @click="detail = null">关闭</button></template><template v-else><button class="btn ghost" @click="editing = false">取消</button><button class="btn primary" :disabled="!!busy" @click="saveEdit">保存修改</button></template></div></section></div>

  <!-- 新建备份 -->
  <div v-if="backupOpen" class="modal-mask" @click.self="backupOpen = false"><section class="modal"><div class="modal-head"><div><h2>新建备份</h2><p>备份保存在数据目录，可随时导出为 ZIP。</p></div><button class="x" @click="backupOpen = false">×</button></div><div class="modal-body"><div class="field"><label>选择实例</label><select class="input" v-model="backupForm.instanceId"><option value="" disabled>请选择…</option><option v-for="i in dash.instances" :key="i.id" :value="i.id" :disabled="i.status === 'running' && backupForm.kind === 'full'">{{ i.name }} {{ i.status === 'running' ? '（运行中，不可完整备份）' : '' }}</option></select></div><div class="choice"><button v-for="k in ['full','config','plugins','workspace']" :key="k" :class="{ on: backupForm.kind === k }" @click="backupForm.kind = k"><b>{{ kindNames[k] }}</b><span>{{ {full:'配置、会话、插件、工作区全都要',config:'DSH_HOME：登录、配置、会话',plugins:'已安装节点插件包与清单',workspace:'只备份工作区项目文件'}[k] }}</span></button></div><div v-if="backupForm.kind === 'full'" class="warn">完整备份包含工作区，体积可能较大。请先停止实例以得到一致快照；运行缓存、日志与进程锁不会被打包。</div><div class="field"><label>备注（可选）</label><input class="input" v-model="backupForm.note" maxlength="120" placeholder="例如：升级前留档"></div></div><div class="modal-foot"><button class="btn ghost" @click="backupOpen = false">取消</button><button class="btn primary" :disabled="!!busy || !backupForm.instanceId" @click="createBackup">{{ busy === 'backup' ? '正在打包…' : '开始备份' }}</button></div></section></div>

  <!-- 日志 -->
  <div v-if="showLogs" class="modal-mask" @click.self="showLogs = null"><section class="modal wide"><div class="modal-head"><div><h2>{{ showLogs }}</h2><p>最新 300 行 · 日志不离开本机</p></div><button class="x" @click="showLogs = null">×</button></div><div class="modal-body"><div class="logbox">{{ logText }}</div></div><div class="modal-foot"><button class="btn primary" @click="showLogs = null">关闭</button></div></section></div>

  <!-- 备份 / 恢复 / 导出：后台执行时保持可见、可响应的进度反馈 -->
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
        <div class="job-tip"><i class="job-pulse" aria-hidden="true"></i><span>处理大量文件时可能需要一些时间，请保持窗口打开。</span></div>
      </section>
    </div>
  </transition>

  <transition name="toast"><div v-if="toast.text" class="toast" :class="{ bad: toast.bad }">{{ toast.text }}</div></transition>
</div>
</template>
