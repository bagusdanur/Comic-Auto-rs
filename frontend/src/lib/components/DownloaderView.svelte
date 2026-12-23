<script lang="ts">
	import {
		Search,
		Download,
		FolderDown,
		Play,
		Trash2,
		RefreshCw,
		Loader2,
		CheckCircle2,
		AlertCircle,
		Globe,
		Layers,
		ChevronRight,
		Sparkles,
		CheckSquare,
		Square,
		BookMarked
	} from 'lucide-svelte';
	import { apiFetch, formatBytes, type Comic } from '$lib/api';
	import { onMount } from 'svelte';

	interface SearchItem {
		source: string;
		id: string;
		title: string;
		cover?: string;
		url?: string;
	}

	interface ChapterItem {
		id: string;
		title: string;
		chapter?: string;
		language?: string;
	}

	interface DownloadTask {
		id: string;
		comic_id?: string;
		title: string;
		slug: string;
		chapter: string;
		source: string;
		mode: string;
		auto_translate: boolean;
		state: string;
		upstream_state?: string;
		pages: number;
		bytes: number;
		dir?: string;
		job_id?: string;
		error?: string;
		started_at: number;
		updated_at: number;
	}

	interface LocalChapterEntry {
		name: string;
		chapter_number: string;
		slug: string;
		page_count: number;
		total_bytes: number;
		updated_at: number;
	}

	interface LocalComicFolder {
		slug: string;
		title_guess: string;
		chapter_count: number;
		total_bytes: number;
		updated_at: number;
		chapters: LocalChapterEntry[];
	}

	let {
		comics = [],
		onEnqueued,
		onGoToQueue,
		onNotify
	}: {
		comics?: Comic[];
		onEnqueued: () => Promise<void>;
		onGoToQueue: () => void;
		onNotify: (msg: string, kind?: 'ok' | 'err') => void;
	} = $props();

	let subTab = $state<'remote' | 'local'>('remote');
	let targetBookId = $state('');

	function normKey(s: string): string {
		return s.toLowerCase().replace(/[^a-z0-9]/g, '');
	}

	function findMatchingBook(titleOrSlug: string): Comic | null {
		const k = normKey(titleOrSlug);
		if (!k) return null;
		return (
			comics.find((c) => normKey(c.slug) === k || normKey(c.title) === k) ?? null
		);
	}

	let selectedTargetBook = $derived(
		targetBookId ? comics.find((c) => c.id === targetBookId) ?? null : null
	);

	// Remote RAW API state
	let configured = $state(true);
	let sources = $state<string[]>([
		'mangadex',
		'asura',
		'thunder',
		'evascan',
		'mist',
		'lua',
		'vortex',
		'qimanga',
		'demon',
		'kagane',
		'mgread'
	]);
	let selectedSource = $state('mangadex');
	let searchQuery = $state('');
	let searching = $state(false);
	let searchResults = $state<SearchItem[]>([]);
	let selectedComic = $state<SearchItem | null>(null);
	let loadingChapters = $state(false);
	let chapters = $state<ChapterItem[]>([]);
	let chapterFilter = $state('');
	let selectedChapterIds = $state<string[]>([]);

	// Download options
	let downloadMode = $state<'original' | 'joined'>('original');
	let autoTranslate = $state(true);
	let quickTitle = $state('');
	let quickChapter = $state('');
	let submittingQuick = $state(false);

	// Live download tasks
	let tasks = $state<DownloadTask[]>([]);
	let activeTaskCount = $derived(
		tasks.filter((t) => !['COMPLETED', 'FAILED'].includes(t.state)).length
	);

	// Local downloads folder state
	let downloadsDir = $state('');
	let localComics = $state<LocalComicFolder[]>([]);
	let loadingLocal = $state(false);
	let localFilter = $state('');
	let expandedSlugs = $state<Record<string, boolean>>({});
	let enqueueingKey = $state('');
	let confirmDeleteKey = $state('');

	let filteredChapters = $derived.by(() => {
		const q = chapterFilter.trim().toLowerCase();
		if (!q) return chapters;
		return chapters.filter(
			(c) =>
				(c.title || '').toLowerCase().includes(q) ||
				(c.chapter || '').toLowerCase().includes(q) ||
				(c.language || '').toLowerCase().includes(q)
		);
	});

	let filteredLocalComics = $derived.by(() => {
		const q = localFilter.trim().toLowerCase();
		if (!q) return localComics;
		return localComics.filter(
			(c) =>
				c.title_guess.toLowerCase().includes(q) ||
				c.slug.toLowerCase().includes(q)
		);
	});

	function extractChapterNumber(ch: ChapterItem): string {
		if (ch.chapter && String(ch.chapter).trim()) return String(ch.chapter).trim();
		const m = (ch.title || '').match(/(?:ch(?:apter)?\.?\s*|#)(\d+(?:\.\d+)?)/i) ||
			(ch.title || '').match(/(\d+(?:\.\d+)?)/);
		return m ? m[1] : ch.title || 'latest';
	}

	async function loadSources() {
		try {
			const res = await apiFetch<{
				configured?: boolean;
				sources?: string[];
				default?: string;
				downloads_dir?: string;
			}>('/downloader/sources');
			configured = res.configured !== false;
			if (res.sources && res.sources.length > 0) {
				sources = res.sources;
			}
			if (res.default && sources.includes(res.default)) {
				selectedSource = res.default;
			}
			if (res.downloads_dir) downloadsDir = res.downloads_dir;
		} catch (err) {
			configured = false;
			onNotify(
				err instanceof Error ? err.message : 'Gagal memuat sumber Ryukomik RAW API.',
				'err'
			);
		}
	}

	async function loadLocalDownloads() {
		loadingLocal = true;
		try {
			const res = await apiFetch<{ downloads_dir: string; comics: LocalComicFolder[] }>(
				'/downloader/local'
			);
			downloadsDir = res.downloads_dir || downloadsDir;
			localComics = res.comics || [];
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal membaca folder downloads.', 'err');
		} finally {
			loadingLocal = false;
		}
	}

	async function loadTasks() {
		try {
			const prevActive = activeTaskCount;
			const list = await apiFetch<DownloadTask[]>('/downloader/tasks');
			tasks = list;
			const nowActive = list.filter((t) => !['COMPLETED', 'FAILED'].includes(t.state)).length;
			if (prevActive > 0 && nowActive < prevActive) {
				await loadLocalDownloads();
				await onEnqueued();
			}
		} catch {
			// Ignore transient poll failures
		}
	}

	async function runSearch(e?: Event) {
		e?.preventDefault();
		const q = searchQuery.trim();
		if (!q || searching) return;
		searching = true;
		selectedComic = null;
		chapters = [];
		selectedChapterIds = [];
		try {
			const params = new URLSearchParams({ q, source: selectedSource });
			const res = await apiFetch<{ results?: SearchItem[] }>(
				`/downloader/search?${params.toString()}`
			);
			searchResults = res.results || [];
			if (searchResults.length === 0) {
				onNotify(`Tidak ada komik ditemukan untuk "${q}" di ${selectedSource}.`, 'err');
			}
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Pencarian gagal.', 'err');
		} finally {
			searching = false;
		}
	}

	async function selectComic(item: SearchItem) {
		selectedComic = item;
		const matched = findMatchingBook(item.title);
		if (matched && !targetBookId) {
			targetBookId = matched.id;
		}
		loadingChapters = true;
		chapters = [];
		selectedChapterIds = [];
		chapterFilter = '';
		try {
			const params = new URLSearchParams({
				source: item.source || selectedSource,
				manga_id: item.id
			});
			const res = await apiFetch<{ count?: number; chapters?: ChapterItem[] }>(
				`/downloader/chapters?${params.toString()}`
			);
			chapters = res.chapters || [];
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memuat daftar chapter.', 'err');
		} finally {
			loadingChapters = false;
		}
	}

	function toggleChapterSelection(id: string) {
		if (selectedChapterIds.includes(id)) {
			selectedChapterIds = selectedChapterIds.filter((x) => x !== id);
		} else {
			selectedChapterIds = [...selectedChapterIds, id];
		}
	}

	function selectLatestFive() {
		selectedChapterIds = filteredChapters.slice(0, 5).map((c) => c.id);
	}

	async function downloadChapter(ch: ChapterItem) {
		if (!selectedComic) return;
		const chNum = extractChapterNumber(ch);
		const effectiveBook = selectedTargetBook ?? findMatchingBook(selectedComic.title);
		try {
			await apiFetch<DownloadTask>('/downloader/download', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					comic_id: effectiveBook?.id,
					source: selectedComic.source || selectedSource,
					manga_id: selectedComic.id,
					chapter_id: ch.id,
					title: selectedComic.title,
					chapter: chNum,
					mode: downloadMode,
					auto_translate: autoTranslate
				})
			});
			const destName = effectiveBook ? effectiveBook.title : selectedComic.title;
			onNotify(
				autoTranslate
					? `Mengunduh "${destName}" Ch. ${chNum} (otomatis diterjemahkan)...`
					: `Mengunduh "${destName}" Ch. ${chNum}...`
			);
			await loadTasks();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memulai unduhan.', 'err');
		}
	}

	async function downloadSelectedChapters() {
		if (!selectedComic || selectedChapterIds.length === 0) return;
		const chosen = chapters.filter((c) => selectedChapterIds.includes(c.id));
		for (const ch of chosen) {
			await downloadChapter(ch);
		}
		selectedChapterIds = [];
	}

	async function submitQuickDownload(e: Event) {
		e.preventDefault();
		const title = quickTitle.trim();
		const chapter = quickChapter.trim();
		if (!title || !chapter || submittingQuick) return;
		const effectiveBook = selectedTargetBook ?? findMatchingBook(title);
		submittingQuick = true;
		try {
			await apiFetch<DownloadTask>('/downloader/download', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					comic_id: effectiveBook?.id,
					title,
					chapter,
					source: selectedSource,
					mode: downloadMode,
					auto_translate: autoTranslate
				})
			});
			const destName = effectiveBook ? effectiveBook.title : title;
			onNotify(
				autoTranslate
					? `Unduh cepat "${destName}" Ch. ${chapter} dimulai (otomatis masuk antrean translasi).`
					: `Unduh cepat "${destName}" Ch. ${chapter} dimulai.`
			);
			quickChapter = '';
			await loadTasks();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memulai unduh cepat.', 'err');
		} finally {
			submittingQuick = false;
		}
	}

	async function enqueueLocal(comic: LocalComicFolder, ch: LocalChapterEntry) {
		const key = `${comic.slug}/${ch.name}`;
		if (enqueueingKey) return;
		enqueueingKey = key;
		const effectiveBook =
			selectedTargetBook ?? findMatchingBook(comic.slug) ?? findMatchingBook(comic.title_guess);
		try {
			const job = await apiFetch<{ id: string }>('/downloader/enqueue-local', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					comic_id: effectiveBook?.id,
					slug: comic.slug,
					chapter_dir: ch.name,
					title: effectiveBook?.title || comic.title_guess,
					chapter: ch.chapter_number,
					raw_mode: 'original'
				})
			});
			const destName = effectiveBook ? effectiveBook.title : comic.title_guess;
			onNotify(
				`"${destName}" Ch. ${ch.chapter_number} (${ch.page_count} hal) masuk antrean translasi.`
			);
			await onEnqueued();
			if (job?.id) {
				onGoToQueue();
			}
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal mengirim ke antrean.', 'err');
		} finally {
			enqueueingKey = '';
		}
	}

	async function deleteLocalChapter(comic: LocalComicFolder, ch: LocalChapterEntry) {
		const key = `${comic.slug}/${ch.name}`;
		if (confirmDeleteKey !== key) {
			confirmDeleteKey = key;
			setTimeout(() => {
				if (confirmDeleteKey === key) confirmDeleteKey = '';
			}, 3500);
			return;
		}
		confirmDeleteKey = '';
		try {
			const params = new URLSearchParams({ slug: comic.slug, chapter: ch.name });
			await apiFetch(`/downloader/local?${params.toString()}`, { method: 'DELETE' });
			onNotify(`Folder raw ${comic.slug}/${ch.name} dihapus.`);
			await loadLocalDownloads();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menghapus folder raw.', 'err');
		}
	}

	function stateBadgeClass(state: string): string {
		if (state === 'COMPLETED') return 'border-emerald-500/30 bg-emerald-500/10 text-emerald-300';
		if (state === 'FAILED') return 'border-rose-500/30 bg-rose-500/10 text-rose-300';
		return 'border-amber-500/30 bg-amber-500/10 text-amber-300';
	}

	onMount(() => {
		loadSources();
		loadLocalDownloads();
		loadTasks();
		const timer = setInterval(() => {
			if (activeTaskCount > 0) {
				loadTasks();
			}
		}, 2500);
		return () => clearInterval(timer);
	});
</script>

<div class="space-y-5">
	<!-- Top Bar & Sub-tabs -->
	<div class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-white/[0.08] bg-[#131317]/80 p-4">
		<div>
			<h2 class="text-sm font-semibold text-zinc-100">Downloader Komik RAW</h2>
			<p class="mt-0.5 text-xs text-zinc-400">
				Cari dan unduh chapter langsung dari Ryukomik RAW API atau kirim folder hasil unduhan lokal ke antrean translasi.
			</p>
		</div>

		<div class="flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-1">
			<button
				type="button"
				onclick={() => (subTab = 'remote')}
				class="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-medium transition {subTab ===
				'remote'
					? 'bg-[#E5484D] text-white'
					: 'text-zinc-400 hover:text-zinc-100'}"
			>
				<Globe class="h-3.5 w-3.5" />
				Cari &amp; Unduh RAW
			</button>
			<button
				type="button"
				onclick={() => {
					subTab = 'local';
					loadLocalDownloads();
				}}
				class="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 text-xs font-medium transition {subTab ===
				'local'
					? 'bg-[#E5484D] text-white'
					: 'text-zinc-400 hover:text-zinc-100'}"
			>
				<FolderDown class="h-3.5 w-3.5" />
				Folder Downloads
				<span class="rounded bg-white/15 px-1.5 py-0.5 font-mono text-[10px]">
					{localComics.length}
				</span>
			</button>
		</div>
	</div>

	<!-- Target Book Selector (keeps Memory & Glossary locked to chosen Book) -->
	<div class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-white/[0.08] bg-[#131317]/65 px-4 py-3">
		<div class="flex items-center gap-2.5 text-xs">
			<BookMarked class="h-4 w-4 shrink-0 text-emerald-400" />
			<div>
				<span class="font-semibold text-zinc-100">Target Buku (Memory &amp; Glossary):</span>
				<span class="ml-1 text-zinc-400">
					{#if selectedTargetBook}
						Semua unduhan &amp; translasi akan dikunci ke buku <strong class="text-emerald-300">{selectedTargetBook.title}</strong>.
					{:else}
						Otomatis cocokkan ke buku yang ada di Rak Komik (atau buka langsung dari dalam Buku).
					{/if}
				</span>
			</div>
		</div>
		<div class="flex items-center gap-2">
			<select
				bind:value={targetBookId}
				class="max-w-[260px] rounded-lg border border-white/10 bg-[#0B0B0D] px-3 py-1.5 text-xs text-zinc-100 outline-none focus:border-emerald-500/60"
			>
				<option value="">Otomatis (Cocokkan / Buat Baru)</option>
				{#each comics as c (c.id)}
					<option value={c.id}>{c.title}</option>
				{/each}
			</select>
			{#if targetBookId}
				<button
					type="button"
					onclick={() => (targetBookId = '')}
					class="rounded-lg border border-white/10 bg-[#0B0B0D] px-2.5 py-1.5 text-[11px] text-zinc-400 hover:text-white"
				>
					Reset
				</button>
			{/if}
		</div>
	</div>

	<!-- Active / Recent Download Tasks Bar -->
	{#if tasks.length > 0}
		<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4">
			<div class="mb-2.5 flex items-center justify-between">
				<div class="flex items-center gap-2 text-xs font-semibold text-zinc-200">
					<Download class="h-3.5 w-3.5 text-[#E5484D]" />
					Aktivitas Unduhan
					{#if activeTaskCount > 0}
						<span class="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 font-mono text-[10px] text-amber-300">
							<Loader2 class="h-3 w-3 animate-spin" />
							{activeTaskCount} berjalan
						</span>
					{/if}
				</div>
				<button
					type="button"
					onclick={loadTasks}
					class="rounded-md border border-white/[0.08] bg-[#0B0B0D] p-1 text-zinc-400 hover:text-white"
					title="Muat ulang status unduhan"
				>
					<RefreshCw class="h-3.5 w-3.5" />
				</button>
			</div>

			<div class="space-y-2">
				{#each tasks.slice(0, 6) as t (t.id)}
					<div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-white/[0.06] bg-[#0B0B0D] px-3 py-2 text-xs">
						<div class="min-w-0 flex-1">
							<div class="flex items-center gap-2">
								<span class="truncate font-medium text-zinc-100">{t.title}</span>
								<span class="rounded bg-white/[0.06] px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
									Ch. {t.chapter}
								</span>
								<span class="font-mono text-[10px] text-zinc-500">{t.source}</span>
							</div>
							{#if t.error}
								<p class="mt-0.5 text-[11px] text-rose-400">{t.error}</p>
							{:else if t.pages > 0}
								<p class="mt-0.5 font-mono text-[11px] text-zinc-500">
									{t.pages} halaman · {formatBytes(t.bytes)}
								</p>
							{/if}
						</div>

						<div class="flex items-center gap-2">
							<span class="inline-flex items-center gap-1 rounded-md border px-2 py-0.5 font-mono text-[10px] font-medium {stateBadgeClass(t.state)}">
								{#if t.state === 'COMPLETED'}
									<CheckCircle2 class="h-3 w-3" />
								{:else if t.state === 'FAILED'}
									<AlertCircle class="h-3 w-3" />
								{:else}
									<Loader2 class="h-3 w-3 animate-spin" />
								{/if}
								{t.state}{t.upstream_state && t.state === 'POLLING' ? ` (${t.upstream_state})` : ''}
							</span>
							{#if t.job_id}
								<button
									type="button"
									onclick={onGoToQueue}
									class="inline-flex items-center gap-1 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-2 py-1 text-[11px] font-medium text-emerald-300 hover:bg-emerald-500/20"
								>
									<Layers class="h-3 w-3" />
									Lihat Antrean
								</button>
							{/if}
						</div>
					</div>
				{/each}
			</div>
		</div>
	{/if}

	{#if subTab === 'remote'}
		{#if !configured}
			<div class="flex items-start gap-2.5 rounded-xl border border-amber-500/30 bg-amber-500/10 p-4 text-xs text-amber-200">
				<AlertCircle class="mt-0.5 h-4 w-4 shrink-0" />
				<div>
					<div class="font-semibold">RAW API belum terkonfigurasi</div>
					<p class="mt-0.5 text-amber-200/80">
						Pastikan <span class="font-mono">RAW_API_URL</span> dan <span class="font-mono">RAW_API_KEY</span> tersedia di environment atau <span class="font-mono">/data/workspace/downloader/raw.env</span>. Tab <strong>Folder Downloads</strong> lokal tetap dapat digunakan.
					</p>
				</div>
			</div>
		{/if}

		<!-- Search & Options Bar -->
		<div class="grid grid-cols-1 gap-4 lg:grid-cols-12">
			<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4 lg:col-span-7">
				<div class="mb-2.5 text-xs font-semibold text-zinc-200">Cari Komik di Sumber RAW</div>
				<form onsubmit={runSearch} class="flex flex-wrap gap-2">
					<select
						bind:value={selectedSource}
						class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
					>
						{#each sources as src}
							<option value={src}>{src}</option>
						{/each}
					</select>
					<input
						bind:value={searchQuery}
						placeholder="Cari judul komik, mis. The Devil and the Ice Witch..."
						class="min-w-[200px] flex-1 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
					/>
					<button
						type="submit"
						disabled={searching || !searchQuery.trim() || !configured}
						class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-4 py-2 text-xs font-semibold text-white hover:bg-[#F2555A] disabled:opacity-45"
					>
						{#if searching}
							<Loader2 class="h-3.5 w-3.5 animate-spin" />
						{:else}
							<Search class="h-3.5 w-3.5" />
						{/if}
						Cari
					</button>
				</form>

				<div class="mt-3 flex flex-wrap items-center gap-4 text-xs text-zinc-300">
					<label class="inline-flex cursor-pointer items-center gap-2">
						<input
							type="checkbox"
							bind:checked={autoTranslate}
							class="h-4 w-4 rounded border-white/[0.12] bg-[#0B0B0D] accent-[#E5484D]"
						/>
						<span class="inline-flex items-center gap-1">
							<Sparkles class="h-3.5 w-3.5 text-[#E5484D]" />
							Otomatis terjemahkan setelah unduh selesai
						</span>
					</label>

					<div class="flex items-center gap-1.5">
						<span class="text-[11px] text-zinc-500">Mode RAW:</span>
						<select
							bind:value={downloadMode}
							class="rounded-md border border-white/[0.08] bg-[#0B0B0D] px-2 py-1 font-mono text-[11px] text-zinc-200 outline-none focus:border-[#E5484D]"
						>
							<option value="original">original (default)</option>
							<option value="joined">joined</option>
						</select>
					</div>
				</div>
			</div>

			<!-- Quick Direct Fetch (Title + Chapter) -->
			<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4 lg:col-span-5">
				<div class="mb-2.5 text-xs font-semibold text-zinc-200">Unduh Cepat (Judul + Nomor Chapter)</div>
				<form onsubmit={submitQuickDownload} class="space-y-2.5">
					<div class="flex gap-2">
						<input
							bind:value={quickTitle}
							placeholder="Judul komik..."
							class="min-w-0 flex-1 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						/>
						<input
							bind:value={quickChapter}
							placeholder="Ch."
							class="w-20 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-2 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						/>
					</div>
					<button
						type="submit"
						disabled={submittingQuick || !quickTitle.trim() || !quickChapter.trim() || !configured}
						class="inline-flex w-full items-center justify-center gap-1.5 rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-3 py-2 text-xs font-semibold text-zinc-100 hover:border-[#E5484D]/60 hover:bg-[#1A1A20] disabled:opacity-45"
					>
						{#if submittingQuick}
							<Loader2 class="h-3.5 w-3.5 animate-spin" />
						{:else}
							<Download class="h-3.5 w-3.5 text-[#E5484D]" />
						{/if}
						{autoTranslate ? 'Unduh & Langsung Terjemahkan' : 'Unduh Chapter ke Folder Downloads'}
					</button>
				</form>
			</div>
		</div>

		<!-- Search Results + Chapter Selector -->
		<div class="grid grid-cols-1 gap-5 lg:grid-cols-12">
			<!-- Left: Search results -->
			<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4 lg:col-span-5">
				<div class="mb-3 flex items-center justify-between">
					<span class="text-xs font-semibold text-zinc-200">
						Hasil Pencarian ({searchResults.length})
					</span>
					<span class="font-mono text-[10px] text-zinc-500">{selectedSource}</span>
				</div>

				{#if searchResults.length === 0}
					<div class="rounded-lg border border-dashed border-white/[0.08] bg-[#0B0B0D]/60 px-4 py-10 text-center text-xs text-zinc-500">
						Ketik judul komik di atas untuk mencari di <span class="font-mono text-zinc-300">{selectedSource}</span>.
					</div>
				{:else}
					<div class="max-h-[460px] space-y-1.5 overflow-y-auto pr-1">
						{#each searchResults as item (item.id + item.source)}
							<button
								type="button"
								onclick={() => selectComic(item)}
								class="flex w-full items-center justify-between gap-2 rounded-lg border px-3 py-2.5 text-left transition {selectedComic?.id ===
								item.id
									? 'border-[#E5484D]/60 bg-[#E5484D]/10 text-white'
									: 'border-white/[0.06] bg-[#0B0B0D] text-zinc-200 hover:border-white/[0.15]'}"
							>
								<div class="min-w-0 flex-1">
									<div class="truncate text-xs font-medium">{item.title}</div>
									<div class="mt-0.5 truncate font-mono text-[10px] text-zinc-500">
										{item.source} · {item.id}
									</div>
								</div>
								<ChevronRight class="h-4 w-4 shrink-0 text-zinc-500" />
							</button>
						{/each}
					</div>
				{/if}
			</div>

			<!-- Right: Chapter list -->
			<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4 lg:col-span-7">
				<div class="mb-3 flex flex-wrap items-center justify-between gap-2">
					<div class="min-w-0">
						<div class="truncate text-xs font-semibold text-zinc-100">
							{selectedComic ? selectedComic.title : 'Daftar Chapter'}
						</div>
						{#if selectedComic}
							<div class="font-mono text-[10px] text-zinc-500">
								{chapters.length} chapter tersedia
							</div>
						{/if}
					</div>

					{#if chapters.length > 0}
						<div class="flex flex-wrap items-center gap-1.5">
							<button
								type="button"
								onclick={selectLatestFive}
								class="rounded-md border border-white/[0.1] bg-[#0B0B0D] px-2.5 py-1 text-[11px] text-zinc-300 hover:text-white"
							>
								Pilih 5 Terbaru
							</button>
							{#if selectedChapterIds.length > 0}
								<button
									type="button"
									onclick={downloadSelectedChapters}
									class="inline-flex items-center gap-1 rounded-md bg-[#E5484D] px-3 py-1 text-[11px] font-semibold text-white hover:bg-[#F2555A]"
								>
									<Download class="h-3 w-3" />
									{autoTranslate ? 'Unduh & TL' : 'Unduh'} ({selectedChapterIds.length})
								</button>
							{/if}
						</div>
					{/if}
				</div>

				{#if loadingChapters}
					<div class="flex items-center justify-center gap-2 py-12 text-xs text-zinc-400">
						<Loader2 class="h-4 w-4 animate-spin text-[#E5484D]" />
						Memuat daftar chapter...
					</div>
				{:else if !selectedComic}
					<div class="rounded-lg border border-dashed border-white/[0.08] bg-[#0B0B0D]/60 px-4 py-12 text-center text-xs text-zinc-500">
						Pilih salah satu komik di sebelah kiri untuk melihat daftar chapter.
					</div>
				{:else if chapters.length === 0}
					<div class="rounded-lg border border-dashed border-white/[0.08] bg-[#0B0B0D]/60 px-4 py-12 text-center text-xs text-zinc-500">
						Belum ada chapter yang tersedia dari sumber ini.
					</div>
				{:else}
					<div class="mb-2.5">
						<input
							bind:value={chapterFilter}
							placeholder="Filter nomor chapter atau bahasa..."
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						/>
					</div>

					<div class="max-h-[410px] space-y-1.5 overflow-y-auto pr-1">
						{#each filteredChapters as ch (ch.id)}
							{@const checked = selectedChapterIds.includes(ch.id)}
							<div class="flex items-center justify-between gap-2 rounded-lg border border-white/[0.06] bg-[#0B0B0D] px-3 py-2 text-xs hover:border-white/[0.14]">
								<button
									type="button"
									onclick={() => toggleChapterSelection(ch.id)}
									class="flex min-w-0 flex-1 items-center gap-2.5 text-left"
								>
									{#if checked}
										<CheckSquare class="h-4 w-4 shrink-0 text-[#E5484D]" />
									{:else}
										<Square class="h-4 w-4 shrink-0 text-zinc-600" />
									{/if}
									<div class="min-w-0 flex-1">
										<div class="truncate font-medium text-zinc-100">{ch.title}</div>
										{#if ch.language}
											<span class="font-mono text-[10px] uppercase text-zinc-500">{ch.language}</span>
										{/if}
									</div>
								</button>
								<button
									type="button"
									onclick={() => downloadChapter(ch)}
									class="inline-flex shrink-0 items-center gap-1 rounded-md border border-white/[0.1] bg-[#131317] px-2.5 py-1 text-[11px] font-medium text-zinc-200 hover:border-[#E5484D]/60 hover:text-white"
								>
									<Download class="h-3 w-3 text-[#E5484D]" />
									{autoTranslate ? 'Unduh + TL' : 'Unduh'}
								</button>
							</div>
						{/each}
					</div>
				{/if}
			</div>
		</div>
	{:else}
		<!-- Local Downloads Browser -->
		<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4">
			<div class="mb-4 flex flex-wrap items-center justify-between gap-3">
				<div>
					<div class="text-xs font-semibold text-zinc-100">
						Folder Downloads Lokal ({localComics.length} komik)
					</div>
					{#if downloadsDir}
						<div class="mt-0.5 font-mono text-[11px] text-zinc-500">{downloadsDir}</div>
					{/if}
				</div>
				<div class="flex items-center gap-2">
					<input
						bind:value={localFilter}
						placeholder="Filter komik..."
						class="w-48 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
					/>
					<button
						type="button"
						onclick={loadLocalDownloads}
						disabled={loadingLocal}
						class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.1] bg-[#0B0B0D] px-3 py-1.5 text-xs font-medium text-zinc-200 hover:text-white"
					>
						<RefreshCw class="h-3.5 w-3.5 {loadingLocal ? 'animate-spin' : ''}" />
						Refresh
					</button>
				</div>
			</div>

			{#if loadingLocal && localComics.length === 0}
				<div class="flex items-center justify-center gap-2 py-12 text-xs text-zinc-400">
					<Loader2 class="h-4 w-4 animate-spin text-[#E5484D]" />
					Memindai folder downloads...
				</div>
			{:else if filteredLocalComics.length === 0}
				<div class="rounded-lg border border-dashed border-white/[0.08] bg-[#0B0B0D]/60 px-4 py-12 text-center text-xs text-zinc-500">
					Belum ada folder chapter raw di direktori downloads.
				</div>
			{:else}
				<div class="space-y-2.5">
					{#each filteredLocalComics as comic (comic.slug)}
						{@const isOpen = expandedSlugs[comic.slug] ?? comic.chapters.length <= 3}
						{@const matchedBook = selectedTargetBook ?? findMatchingBook(comic.slug) ?? findMatchingBook(comic.title_guess)}
						<div class="overflow-hidden rounded-xl border border-white/[0.08] bg-[#0B0B0D]">
							<button
								type="button"
								onclick={() => (expandedSlugs = { ...expandedSlugs, [comic.slug]: !isOpen })}
								class="flex w-full items-center justify-between gap-3 px-4 py-3 text-left hover:bg-white/[0.02]"
							>
								<div class="min-w-0">
									<div class="flex flex-wrap items-center gap-2">
										<span class="truncate text-sm font-semibold text-zinc-100">{comic.title_guess}</span>
										{#if matchedBook}
											<span class="inline-flex items-center gap-1 rounded-full border border-emerald-500/30 bg-emerald-500/12 px-2 py-0.5 text-[10px] font-semibold text-emerald-300">
												<BookMarked class="h-2.5 w-2.5" />
												Buku: {matchedBook.title}
											</span>
										{/if}
									</div>
									<div class="mt-0.5 flex flex-wrap items-center gap-2 font-mono text-[11px] text-zinc-500">
										<span>{comic.slug}</span>
										<span>·</span>
										<span>{comic.chapter_count} chapter</span>
										<span>·</span>
										<span>{formatBytes(comic.total_bytes)}</span>
									</div>
								</div>
								<ChevronRight
									class="h-4 w-4 shrink-0 text-zinc-500 transition-transform {isOpen ? 'rotate-90' : ''}"
								/>
							</button>

							{#if isOpen}
								<div class="border-t border-white/[0.06] bg-[#101014] px-4 py-2.5">
									<div class="space-y-1.5">
										{#each comic.chapters as ch (ch.name)}
											{@const key = `${comic.slug}/${ch.name}`}
											<div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-white/[0.06] bg-[#131317] px-3 py-2 text-xs">
												<div class="flex items-center gap-2.5">
													<span class="rounded bg-white/[0.07] px-2 py-0.5 font-mono text-[11px] font-semibold text-zinc-100">
														Ch. {ch.chapter_number}
													</span>
													<span class="font-mono text-[11px] text-zinc-400">
														{ch.page_count} halaman · {formatBytes(ch.total_bytes)}
													</span>
												</div>

												<div class="flex items-center gap-1.5">
													<button
														type="button"
														disabled={enqueueingKey === key}
														onclick={() => enqueueLocal(comic, ch)}
														class="inline-flex items-center gap-1.5 rounded-md bg-[#E5484D] px-3 py-1.5 text-[11px] font-semibold text-white hover:bg-[#F2555A] disabled:opacity-50"
													>
														{#if enqueueingKey === key}
															<Loader2 class="h-3.5 w-3.5 animate-spin" />
														{:else}
															<Play class="h-3.5 w-3.5" />
														{/if}
														Terjemahkan
													</button>
													<button
														type="button"
														onclick={() => deleteLocalChapter(comic, ch)}
														class="inline-flex items-center gap-1 rounded-md border px-2.5 py-1.5 text-[11px] font-medium transition {confirmDeleteKey ===
														key
															? 'border-rose-500 bg-rose-600 text-white'
															: 'border-white/[0.08] bg-[#0B0B0D] text-zinc-400 hover:border-rose-500/40 hover:text-rose-300'}"
														title="Hapus folder raw dari disk"
													>
														<Trash2 class="h-3.5 w-3.5" />
														{confirmDeleteKey === key ? 'Konfirmasi Hapus?' : ''}
													</button>
												</div>
											</div>
										{/each}
									</div>
								</div>
							{/if}
						</div>
					{/each}
				</div>
			{/if}
		</div>
	{/if}
</div>
