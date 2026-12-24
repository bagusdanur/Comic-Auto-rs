<script lang="ts">
	import {
		BookOpen,
		Layers,
		PenSquare,
		SlidersHorizontal,
		Plus,
		CheckCircle2,
		AlertCircle,
		X,
		Menu,
		BookPlus,
		CloudDownload
	} from 'lucide-svelte';
	import QueueView from '$lib/components/QueueView.svelte';
	import EditorView from '$lib/components/EditorView.svelte';
	import LibraryView from '$lib/components/LibraryView.svelte';
	import DownloaderView from '$lib/components/DownloaderView.svelte';
	import SettingsView from '$lib/components/SettingsView.svelte';
	import WebtoonReader from '$lib/components/WebtoonReader.svelte';
	import MemoryModal from '$lib/components/MemoryModal.svelte';
	import { apiFetch, type Comic, type Job, type SystemStatus } from '$lib/api';
	import { onMount } from 'svelte';

	type TabKey = 'library' | 'downloader' | 'queue' | 'editor' | 'settings';

	let activeTab = $state<TabKey>('library');
	let editorJobId = $state('');
	let editorPageId = $state('');
	let mobileMenuOpen = $state(false);
	let requestedBookId = $state<string | null>(null);
	let libraryResetSignal = $state(0);

	// Fullscreen Webtoon Scroll Reader state (single job OR merged full chapter)
	let readerJob = $state<Job | null>(null);
	let mergedReaderChapter = $state<{ title: string; titleSlug: string; chapter: string } | null>(null);
	let readerInitialPage = $state(0);

	// Memory & Glossary editor modal state
	let memoryTarget = $state<{ title: string; slug: string; comicId?: string } | null>(null);

	let status = $state<SystemStatus | null>(null);
	let comics = $state<Comic[]>([]);
	let jobs = $state<Job[]>([]);

	// Create comic book modal
	let showCreateComic = $state(false);
	let newComicTitle = $state('');
	let newComicCategory = $state<'manhwa' | 'manga' | 'manhua'>('manhwa');
	let newComicRawLang = $state<'auto' | 'en' | 'ko' | 'ja' | 'zh'>('auto');
	let creatingComic = $state(false);

	// Toast stack
	let toasts = $state<Array<{ id: number; msg: string; kind: 'ok' | 'err' }>>([]);
	let toastSeq = 0;

	let activeQueueCount = $derived(
		(status?.queue.PROCESSING ?? 0) +
			(status?.queue.QUEUED ?? 0) +
			(status?.queue.WAITING_RESOURCE ?? 0)
	);

	function notify(msg: string, kind: 'ok' | 'err' = 'ok') {
		const id = ++toastSeq;
		toasts = [...toasts, { id, msg, kind }];
		setTimeout(() => {
			toasts = toasts.filter((t) => t.id !== id);
		}, 4000);
	}

	async function refreshStatus() {
		try {
			status = await apiFetch<SystemStatus>('/system/status');
		} catch (err) {
			notify(err instanceof Error ? err.message : 'Gagal membaca status sistem.', 'err');
		}
	}

	async function refreshAll() {
		try {
			const [s, j, c] = await Promise.all([
				apiFetch<SystemStatus>('/system/status'),
				apiFetch<Job[]>('/jobs?limit=40'),
				apiFetch<Comic[]>('/comics')
			]);
			status = s;
			jobs = j;
			comics = c;
		} catch (err) {
			notify(err instanceof Error ? err.message : 'Gagal memuat data dashboard.', 'err');
		}
	}

	function openEditor(jobId: string, pageId = '') {
		readerJob = null;
		mergedReaderChapter = null;
		editorJobId = jobId;
		editorPageId = pageId;
		activeTab = 'editor';
		mobileMenuOpen = false;
	}

	function openReader(job: Job, pageIndex = 0) {
		mergedReaderChapter = null;
		readerJob = job;
		readerInitialPage = pageIndex;
		mobileMenuOpen = false;
	}

	function openMergedReader(ch: { title: string; titleSlug: string; chapter: string }) {
		readerJob = null;
		mergedReaderChapter = ch;
		readerInitialPage = 0;
		mobileMenuOpen = false;
	}

	function goToShelfHome() {
		activeTab = 'library';
		requestedBookId = null;
		libraryResetSignal += 1;
		mobileMenuOpen = false;
	}

	async function createComic() {
		const title = newComicTitle.trim();
		if (!title || creatingComic) return;
		creatingComic = true;
		try {
			const created = await apiFetch<{ id?: string }>('/comics', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					title,
					category: newComicCategory,
					raw_language: newComicRawLang
				})
			});
			showCreateComic = false;
			newComicTitle = '';
			newComicRawLang = 'auto';
			notify(`Buku komik "${title}" ditambahkan ke rak.`);
			await refreshAll();
			if (created?.id) {
				activeTab = 'library';
				requestedBookId = created.id;
			}
		} catch (err) {
			notify(err instanceof Error ? err.message : 'Gagal membuat buku komik.', 'err');
		} finally {
			creatingComic = false;
		}
	}

	onMount(() => {
		refreshAll();
		const timer = setInterval(() => {
			refreshStatus();
			apiFetch<Job[]>('/jobs?limit=40')
				.then((j) => (jobs = j))
				.catch(() => {});
			apiFetch<Comic[]>('/comics')
				.then((c) => (comics = c))
				.catch(() => {});
		}, 4000);
		return () => clearInterval(timer);
	});

	const navItems: Array<{ key: TabKey; label: string; icon: typeof BookOpen }> = [
		{ key: 'library', label: 'Rak Komik', icon: BookOpen },
		{ key: 'downloader', label: 'Downloader', icon: CloudDownload },
		{ key: 'queue', label: 'Antrean', icon: Layers },
		{ key: 'editor', label: 'Editor Bubble', icon: PenSquare },
		{ key: 'settings', label: 'Pengaturan', icon: SlidersHorizontal }
	];

	const categoryChoices: Array<{ id: 'manhwa' | 'manga' | 'manhua'; label: string; desc: string }> = [
		{ id: 'manhwa', label: 'Manhwa', desc: 'Webtoon vertikal berwarna' },
		{ id: 'manga', label: 'Manga', desc: 'Halaman hitam-putih / cetak' },
		{ id: 'manhua', label: 'Manhua', desc: 'Komik gulir berwarna' }
	];

	const rawLangChoices: Array<{ id: 'auto' | 'en' | 'ko' | 'ja' | 'zh'; label: string }> = [
		{ id: 'auto', label: 'Auto (EN / ZH)' },
		{ id: 'en', label: 'English (EN)' },
		{ id: 'ko', label: 'Korea (KR · Hangul)' },
		{ id: 'ja', label: 'Jepang (JP · Vertikal RTL)' },
		{ id: 'zh', label: 'Cina (ZH · Hanzi)' }
	];
</script>

<div class="flex min-h-screen flex-col bg-[#0B0B0D] text-[#F4F4F6]">
	<!-- Modern Editorial Top Studio Bar -->
	<header class="sticky top-0 z-30 border-b border-white/[0.07] bg-[#0B0B0D]/88 backdrop-blur-xl">
		<div class="mx-auto flex h-16 w-full max-w-[1380px] items-center justify-between gap-4 px-4 sm:px-6">
			<!-- Brand -->
			<div class="flex items-center gap-3">
				<button
					type="button"
					onclick={() => (mobileMenuOpen = !mobileMenuOpen)}
					class="rounded-lg border border-white/10 bg-[#141419] p-2 text-zinc-300 hover:text-white md:hidden"
					aria-label="Menu navigasi"
				>
					<Menu class="h-4 w-4" />
				</button>

				<button
					type="button"
					onclick={goToShelfHome}
					class="group flex items-center gap-2.5 text-left"
				>
					<div class="flex h-9 w-9 items-center justify-center rounded-xl bg-[#E5484D] text-white shadow-sm transition group-hover:bg-[#F2555A]">
						<svg class="h-[18px] w-[18px]" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2">
							<path d="M4 5.5A1.5 1.5 0 0 1 5.5 4h13A1.5 1.5 0 0 1 20 5.5v10a1.5 1.5 0 0 1-1.5 1.5H10l-4.5 3.5V17H5.5A1.5 1.5 0 0 1 4 15.5v-10Z" />
							<path d="M8 9h8M8 12.5h5" />
						</svg>
					</div>
					<div>
						<div class="text-[15px] font-bold tracking-tight text-white">Ryukomik</div>
						<div class="font-mono text-[10px] tracking-[0.14em] text-zinc-500 uppercase">Studio Rust v5</div>
					</div>
				</button>
			</div>

			<!-- Center Navigation -->
			<nav class="hidden items-center gap-1 rounded-xl border border-white/[0.07] bg-[#131317] p-1 md:flex">
				{#each navItems as item}
					{@const Icon = item.icon}
					{@const active = activeTab === item.key}
					<button
						type="button"
						onclick={() => {
							if (item.key === 'library' && activeTab === 'library') {
								goToShelfHome();
							} else {
								activeTab = item.key;
							}
						}}
						class="flex items-center gap-2 rounded-lg px-3.5 py-1.5 text-xs font-semibold transition {active
							? 'bg-[#1F1F27] text-white shadow-xs'
							: 'text-zinc-400 hover:bg-white/[0.04] hover:text-zinc-200'}"
					>
						<Icon class="h-3.5 w-3.5 {active ? 'text-[#E5484D]' : 'text-zinc-500'}" />
						<span>{item.label}</span>
						{#if item.key === 'queue' && activeQueueCount > 0}
							<span class="rounded-full bg-[#E5484D] px-1.5 py-0.2 font-mono text-[10px] font-bold text-white">
								{activeQueueCount}
							</span>
						{/if}
					</button>
				{/each}
			</nav>

			<!-- Right Status & Primary CTA -->
			<div class="flex items-center gap-2.5">
				{#if status}
					<div class="hidden items-center gap-2 rounded-lg border border-white/[0.07] bg-[#131317] px-2.5 py-1.5 font-mono text-[11px] lg:flex">
						<span
							class="h-2 w-2 rounded-full {status.worker.status === 'processing'
								? 'bg-sky-400'
								: 'bg-emerald-400'}"
						></span>
						<span class="text-zinc-300">
							{status.worker.status === 'processing' ? 'PROSES' : 'SIAP'}
						</span>
						<span class="text-zinc-600">|</span>
						<span class="text-zinc-400">{status.memory.processRssMb.toFixed(0)} MB</span>
					</div>
				{/if}

				<button
					type="button"
					onclick={() => (showCreateComic = true)}
					class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-3.5 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A]"
				>
					<Plus class="h-3.5 w-3.5" />
					<span class="hidden sm:inline">Buku Baru</span>
					<span class="sm:hidden">Baru</span>
				</button>
			</div>
		</div>

		<!-- Mobile Navigation Drawer -->
		{#if mobileMenuOpen}
			<div class="border-t border-white/[0.07] bg-[#131317] p-3 md:hidden">
				<div class="grid grid-cols-2 gap-2">
					{#each navItems as item}
						{@const Icon = item.icon}
						<button
							type="button"
							onclick={() => {
								activeTab = item.key;
								mobileMenuOpen = false;
							}}
							class="flex items-center gap-2 rounded-lg px-3 py-2 text-xs font-semibold {activeTab === item.key
								? 'bg-[#E5484D] text-white'
								: 'bg-[#1A1A21] text-zinc-300'}"
						>
							<Icon class="h-3.5 w-3.5" />
							{item.label}
						</button>
					{/each}
				</div>
			</div>
		{/if}
	</header>

	<!-- Main Workspace -->
	<main class="mx-auto w-full max-w-[1380px] flex-1 px-4 py-6 sm:px-6 lg:py-8">
		{#if activeTab === 'library'}
			<LibraryView
				{comics}
				{jobs}
				openBookId={requestedBookId}
				resetSignal={libraryResetSignal}
				onConsumedBookId={() => (requestedBookId = null)}
				onRefresh={refreshAll}
				onOpenCreateComic={() => (showCreateComic = true)}
				onOpenMergedReader={openMergedReader}
				onOpenReader={(job) => openReader(job, 0)}
				onOpenEditor={openEditor}
				onOpenMemory={(t) => (memoryTarget = t)}
				onNotify={notify}
			/>
		{:else if activeTab === 'downloader'}
			<DownloaderView
				{comics}
				onEnqueued={refreshAll}
				onGoToQueue={() => (activeTab = 'queue')}
				onNotify={notify}
			/>
		{:else if activeTab === 'queue'}
			<QueueView
				{comics}
				{jobs}
				onRefresh={refreshAll}
				onOpenEditor={openEditor}
				onOpenReader={(job) => openReader(job, 0)}
				onOpenMergedReader={openMergedReader}
				onOpenMemory={(t) => (memoryTarget = t)}
				onOpenCreateComic={() => (showCreateComic = true)}
				onNotify={notify}
			/>
		{:else if activeTab === 'editor'}
			<EditorView
				{jobs}
				initialJobId={editorJobId}
				initialPageId={editorPageId}
				onOpenReader={openReader}
				onNotify={notify}
			/>
		{:else}
			<SettingsView {status} onRefreshStatus={refreshStatus} onNotify={notify} />
		{/if}
	</main>
</div>

<!-- Fullscreen Webtoon Scroll Reader Overlay (Single Job OR Merged Full Chapter) -->
{#if readerJob || mergedReaderChapter}
	<WebtoonReader
		job={readerJob}
		mergedChapter={mergedReaderChapter}
		initialPageIndex={readerInitialPage}
		onClose={() => {
			readerJob = null;
			mergedReaderChapter = null;
		}}
		onEditPage={(jobId, pageId) => openEditor(jobId, pageId)}
	/>
{/if}

<!-- Memory & Glossary Modal -->
{#if memoryTarget}
	<MemoryModal
		title={memoryTarget.title}
		slug={memoryTarget.slug}
		comicId={memoryTarget.comicId}
		onClose={() => (memoryTarget = null)}
		onNotify={notify}
	/>
{/if}

<!-- Create Comic Book Modal -->
{#if showCreateComic}
	<div
		class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-sm"
		role="dialog"
		aria-modal="true"
	>
		<div class="w-full max-w-md rounded-2xl border border-white/10 bg-[#131317] p-6 shadow-2xl">
			<div class="flex items-start justify-between gap-3">
				<div class="flex items-center gap-3">
					<div class="flex h-10 w-10 items-center justify-center rounded-xl bg-[#E5484D]/15 text-[#E5484D]">
						<BookPlus class="h-5 w-5" />
					</div>
					<div>
						<h3 class="text-base font-bold text-white">Tambah Buku Komik Baru</h3>
						<p class="text-xs text-zinc-400">Buku baru otomatis siap diisi chapter &amp; memory khusus.</p>
					</div>
				</div>
				<button
					type="button"
					onclick={() => (showCreateComic = false)}
					class="rounded-lg p-1 text-zinc-500 hover:bg-white/5 hover:text-zinc-200"
				>
					<X class="h-4 w-4" />
				</button>
			</div>

			<form
				onsubmit={(e) => {
					e.preventDefault();
					createComic();
				}}
				class="mt-5 space-y-4"
			>
				<div>
					<label class="mb-1.5 block text-xs font-medium text-zinc-300" for="new-comic-title">
						Judul Komik
					</label>
					<input
						id="new-comic-title"
						bind:value={newComicTitle}
						placeholder="Contoh: The Devil and the Ice Witch"
						class="w-full rounded-xl border border-white/10 bg-[#0B0B0D] px-3.5 py-2.5 text-sm text-white placeholder-zinc-600 outline-none focus:border-[#E5484D]"
					/>
				</div>

				<div>
					<span class="mb-1.5 block text-xs font-medium text-zinc-300">Format Buku</span>
					<div class="grid grid-cols-3 gap-2">
						{#each categoryChoices as cat}
							<button
								type="button"
								onclick={() => (newComicCategory = cat.id)}
								class="rounded-xl border px-3 py-2.5 text-left transition {newComicCategory === cat.id
									? 'border-[#E5484D] bg-[#E5484D]/12 text-white'
									: 'border-white/8 bg-[#0B0B0D] text-zinc-400 hover:border-white/15 hover:text-zinc-200'}"
							>
								<div class="text-xs font-semibold">{cat.label}</div>
								<div class="mt-0.5 text-[10px] leading-snug text-zinc-500">{cat.desc}</div>
							</button>
						{/each}
					</div>
				</div>

				<div>
					<label class="mb-1.5 block text-xs font-medium text-zinc-300" for="new-comic-lang">
						Bahasa RAW Sumber
					</label>
					<select
						id="new-comic-lang"
						bind:value={newComicRawLang}
						class="w-full rounded-xl border border-white/10 bg-[#0B0B0D] px-3.5 py-2.5 text-xs font-medium text-white outline-none focus:border-[#E5484D]"
					>
						{#each rawLangChoices as opt}
							<option value={opt.id}>{opt.label}</option>
						{/each}
					</select>
					<p class="mt-1 text-[11px] text-zinc-500">
						Pilih <span class="text-zinc-300">Korea</span> untuk RAW Hangul, <span class="text-zinc-300">Jepang</span> untuk teks vertikal kanan-ke-kiri, atau <span class="text-zinc-300">Cina</span> untuk Manhua Hanzi.
					</p>
				</div>

				<div class="flex justify-end gap-2 pt-2">
					<button
						type="button"
						onclick={() => (showCreateComic = false)}
						class="rounded-xl border border-white/10 px-4 py-2 text-xs font-medium text-zinc-300 hover:bg-white/5"
					>
						Batal
					</button>
					<button
						type="submit"
						disabled={!newComicTitle.trim() || creatingComic}
						class="rounded-xl bg-[#E5484D] px-4 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A] disabled:opacity-45"
					>
						{creatingComic ? 'Menyimpan...' : 'Buat Buku Komik'}
					</button>
				</div>
			</form>
		</div>
	</div>
{/if}

<!-- Toast Stack -->
<div class="fixed right-5 bottom-5 z-50 flex flex-col gap-2">
	{#each toasts as t (t.id)}
		<div
			class="flex items-center gap-2.5 rounded-xl border px-4 py-2.5 text-xs font-medium shadow-2xl backdrop-blur-md {t.kind === 'err'
				? 'border-[#E5484D]/40 bg-[#161216]/95 text-rose-200'
				: 'border-white/12 bg-[#141419]/95 text-zinc-100'}"
		>
			{#if t.kind === 'err'}
				<AlertCircle class="h-4 w-4 shrink-0 text-[#E5484D]" />
			{:else}
				<CheckCircle2 class="h-4 w-4 shrink-0 text-emerald-400" />
			{/if}
			<span>{t.msg}</span>
		</div>
	{/each}
</div>
