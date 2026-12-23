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
		Link2,
		Unlink,
		Sparkles,
		CheckSquare,
		Square,
		BookMarked,
		ChevronRight
	} from 'lucide-svelte';
	import { untrack } from 'svelte';
	import { apiFetch, formatBytes, type Chapter, type Comic } from '$lib/api';

	interface RawLink {
		source: string;
		manga_id: string;
		raw_title: string;
		cover?: string;
		url?: string;
	}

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
		comic,
		bookChapters = [],
		onEnqueued,
		onNotify
	}: {
		comic: Comic;
		bookChapters: Chapter[];
		onEnqueued: () => Promise<void>;
		onNotify: (msg: string, kind?: 'ok' | 'err') => void;
	} = $props();

	let configured = $state(true);
	let sources = $state<string[]>([
		'thunder',
		'mangadex',
		'asura',
		'evascan',
		'mist',
		'lua',
		'vortex',
		'qimanga',
		'demon',
		'kagane',
		'mgread'
	]);
	let selectedSource = $state('thunder');

	// Saved RAW link for this Book
	let rawLink = $state<RawLink | null>(null);
	let loadingLink = $state(false);
	let showSearchBox = $state(true);

	// Search & remote chapters state
	let searchQuery = $state('');
	let searching = $state(false);
	let searchResults = $state<SearchItem[]>([]);
	let loadingChapters = $state(false);
	let remoteChapters = $state<ChapterItem[]>([]);
	let chapterFilter = $state('');
	let selectedChapterIds = $state<string[]>([]);

	// Options & Quick Download
	let downloadMode = $state<'original' | 'joined'>('original');
	let autoTranslate = $state(true);
	let quickChapter = $state('');
	let submittingQuick = $state(false);

	// Local RAWs matching this Book
	let localFolder = $state<LocalComicFolder | null>(null);
	let loadingLocal = $state(false);
	let enqueueingKey = $state('');
	let confirmDeleteKey = $state('');

	// Tasks belonging to this Book
	let allTasks = $state<DownloadTask[]>([]);
	let bookTasks = $derived(
		allTasks.filter(
			(t) =>
				t.comic_id === comic.id ||
				t.slug.toLowerCase() === (comic.slug || '').toLowerCase()
		)
	);
	let activeTaskCount = $derived(
		bookTasks.filter((t) => !['COMPLETED', 'FAILED'].includes(t.state)).length
	);

	// Set of normalized chapter numbers already in this Book / local downloads
	function normalizeChapterNum(raw: string): string {
		const s = String(raw || '').trim().toLowerCase().replace(/^ch(?:apter)?\.?\s*/i, '');
		const n = Number(s);
		if (Number.isFinite(n) && s !== '') return String(n);
		return s;
	}

	let translatedChapterSet = $derived.by(() => {
		const set = new Set<string>();
		for (const ch of bookChapters) {
			if ((ch.page_count ?? 0) > 0 || (ch.job_count ?? 0) > 0) {
				set.add(normalizeChapterNum(ch.number));
			}
		}
		return set;
	});

	let localChapterMap = $derived.by(() => {
		const map = new Map<string, LocalChapterEntry>();
		for (const ch of localFolder?.chapters ?? []) {
			map.set(normalizeChapterNum(ch.chapter_number), ch);
		}
		return map;
	});

	let filteredRemoteChapters = $derived.by(() => {
		const q = chapterFilter.trim().toLowerCase();
		if (!q) return remoteChapters;
		return remoteChapters.filter(
			(c) =>
				(c.title || '').toLowerCase().includes(q) ||
				(c.chapter || '').toLowerCase().includes(q) ||
				(c.language || '').toLowerCase().includes(q)
		);
	});

	function extractChapterNumber(ch: ChapterItem): string {
		if (ch.chapter && String(ch.chapter).trim()) return String(ch.chapter).trim();
		const m =
			(ch.title || '').match(/(?:ch(?:apter)?\.?\s*|#)(\d+(?:\.\d+)?)/i) ||
			(ch.title || '').match(/(\d+(?:\.\d+)?)/);
		return m ? m[1] : ch.title || 'latest';
	}

	async function loadSources() {
		try {
			const res = await apiFetch<{
				configured?: boolean;
				sources?: string[];
				default?: string;
			}>('/downloader/sources');
			configured = res.configured !== false;
			if (res.sources && res.sources.length > 0) {
				sources = res.sources;
			}
			if (!rawLink && res.default && sources.includes(res.default)) {
				selectedSource = res.default;
			}
		} catch {
			configured = false;
		}
	}

	async function loadRawLinkAndChapters(comicId: string) {
		loadingLink = true;
		rawLink = null;
		remoteChapters = [];
		selectedChapterIds = [];
		searchResults = [];
		searchQuery = comic.title;
		try {
			const res = await apiFetch<{ linked: boolean; link: RawLink | null }>(
				`/comics/${comicId}/raw-link`
			);
			if (res.linked && res.link) {
				rawLink = res.link;
				selectedSource = res.link.source || selectedSource;
				showSearchBox = false;
				await fetchChaptersForLink(res.link);
			} else {
				showSearchBox = true;
			}
		} catch {
			showSearchBox = true;
		} finally {
			loadingLink = false;
		}
	}

	async function fetchChaptersForLink(link: RawLink) {
		loadingChapters = true;
		remoteChapters = [];
		selectedChapterIds = [];
		chapterFilter = '';
		try {
			const params = new URLSearchParams({
				source: link.source,
				manga_id: link.manga_id
			});
			const res = await apiFetch<{ chapters?: ChapterItem[] }>(
				`/downloader/chapters?${params.toString()}`
			);
			remoteChapters = res.chapters || [];
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memuat daftar chapter RAW.', 'err');
		} finally {
			loadingChapters = false;
		}
	}

	async function loadLocalForBook() {
		loadingLocal = true;
		try {
			const res = await apiFetch<{ comics: LocalComicFolder[] }>('/downloader/local');
			const slugLc = (comic.slug || '').toLowerCase();
			const titleLc = (comic.title || '').toLowerCase();
			localFolder =
				(res.comics || []).find(
					(c) =>
						c.slug.toLowerCase() === slugLc ||
						c.title_guess.toLowerCase() === titleLc
				) ?? null;
		} catch {
			// Ignore transient error
		} finally {
			loadingLocal = false;
		}
	}

	async function loadTasks() {
		try {
			const prevActive = activeTaskCount;
			const list = await apiFetch<DownloadTask[]>('/downloader/tasks');
			allTasks = list;
			const nowActive = list
				.filter(
					(t) =>
						(t.comic_id === comic.id ||
							t.slug.toLowerCase() === (comic.slug || '').toLowerCase()) &&
						!['COMPLETED', 'FAILED'].includes(t.state)
				)
				.length;
			if (prevActive > 0 && nowActive < prevActive) {
				await loadLocalForBook();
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
		searchResults = [];
		try {
			const params = new URLSearchParams({ q, source: selectedSource });
			const res = await apiFetch<{ results?: SearchItem[] }>(
				`/downloader/search?${params.toString()}`
			);
			searchResults = res.results || [];
			if (searchResults.length === 0) {
				onNotify(`Tidak ditemukan "${q}" di sumber ${selectedSource}. Coba ganti sumber.`, 'err');
			}
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Pencarian RAW gagal.', 'err');
		} finally {
			searching = false;
		}
	}

	async function linkAndSelectSeries(item: SearchItem) {
		const payload: RawLink = {
			source: item.source || selectedSource,
			manga_id: item.id,
			raw_title: item.title,
			cover: item.cover,
			url: item.url
		};
		try {
			await apiFetch(`/comics/${comic.id}/raw-link`, {
				method: 'PUT',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify(payload)
			});
			rawLink = payload;
			showSearchBox = false;
			onNotify(`Sumber RAW "${item.title}" (${payload.source}) ditautkan ke buku "${comic.title}".`);
			await fetchChaptersForLink(payload);
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menyimpan tautan sumber RAW.', 'err');
		}
	}

	async function unlinkRawSource() {
		try {
			await apiFetch(`/comics/${comic.id}/raw-link`, { method: 'DELETE' });
			rawLink = null;
			remoteChapters = [];
			selectedChapterIds = [];
			showSearchBox = true;
			searchQuery = comic.title;
			onNotify(`Tautan sumber RAW untuk "${comic.title}" dilepas.`);
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal melepas tautan RAW.', 'err');
		}
	}

	function toggleChapterSelection(id: string) {
		if (selectedChapterIds.includes(id)) {
			selectedChapterIds = selectedChapterIds.filter((x) => x !== id);
		} else {
			selectedChapterIds = [...selectedChapterIds, id];
		}
	}

	function selectLatestFiveUntranslated() {
		const candidates = filteredRemoteChapters.filter(
			(c) => !translatedChapterSet.has(normalizeChapterNum(extractChapterNumber(c)))
		);
		const pool = candidates.length > 0 ? candidates : filteredRemoteChapters;
		selectedChapterIds = pool.slice(0, 5).map((c) => c.id);
	}

	async function downloadChapter(ch: ChapterItem) {
		if (!rawLink) return;
		const chNum = extractChapterNumber(ch);
		try {
			await apiFetch<DownloadTask>('/downloader/download', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					comic_id: comic.id,
					source: rawLink.source,
					manga_id: rawLink.manga_id,
					chapter_id: ch.id,
					title: rawLink.raw_title || comic.title,
					chapter: chNum,
					mode: downloadMode,
					auto_translate: autoTranslate
				})
			});
			onNotify(
				autoTranslate
					? `Mengunduh Ch. ${chNum} ke buku "${comic.title}" (otomatis diterjemahkan dengan Memory buku ini)...`
					: `Mengunduh RAW Ch. ${chNum} ke folder "${comic.slug}"...`
			);
			await loadTasks();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memulai unduhan.', 'err');
		}
	}

	async function downloadSelectedChapters() {
		if (!rawLink || selectedChapterIds.length === 0) return;
		const chosen = remoteChapters.filter((c) => selectedChapterIds.includes(c.id));
		for (const ch of chosen) {
			await downloadChapter(ch);
		}
		selectedChapterIds = [];
	}

	async function submitQuickDownload(e: Event) {
		e.preventDefault();
		const ch = quickChapter.trim();
		if (!ch || submittingQuick) return;
		submittingQuick = true;
		try {
			await apiFetch<DownloadTask>('/downloader/download', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					comic_id: comic.id,
					title: rawLink?.raw_title || comic.title,
					chapter: ch,
					source: rawLink?.source || selectedSource,
					mode: downloadMode,
					auto_translate: autoTranslate
				})
			});
			onNotify(
				autoTranslate
					? `Unduh cepat Ch. ${ch} untuk "${comic.title}" dimulai (otomatis TL ke buku ini).`
					: `Unduh cepat RAW Ch. ${ch} untuk "${comic.title}" dimulai.`
			);
			quickChapter = '';
			await loadTasks();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal unduh cepat.', 'err');
		} finally {
			submittingQuick = false;
		}
	}

	async function enqueueLocalToThisBook(ch: LocalChapterEntry) {
		if (!localFolder || enqueueingKey) return;
		const key = `${localFolder.slug}/${ch.name}`;
		enqueueingKey = key;
		try {
			await apiFetch<{ id: string }>('/downloader/enqueue-local', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					comic_id: comic.id,
					slug: localFolder.slug,
					chapter_dir: ch.name,
					title: comic.title,
					chapter: ch.chapter_number,
					raw_mode: 'original'
				})
			});
			onNotify(
				`Ch. ${ch.chapter_number} (${ch.page_count} hal) masuk antrean translasi buku "${comic.title}" (Memory konsisten).`
			);
			await onEnqueued();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal mengirim ke antrean.', 'err');
		} finally {
			enqueueingKey = '';
		}
	}

	async function deleteLocalChapter(ch: LocalChapterEntry) {
		if (!localFolder) return;
		const key = `${localFolder.slug}/${ch.name}`;
		if (confirmDeleteKey !== key) {
			confirmDeleteKey = key;
			setTimeout(() => {
				if (confirmDeleteKey === key) confirmDeleteKey = '';
			}, 3500);
			return;
		}
		confirmDeleteKey = '';
		try {
			const params = new URLSearchParams({ slug: localFolder.slug, chapter: ch.name });
			await apiFetch(`/downloader/local?${params.toString()}`, { method: 'DELETE' });
			onNotify(`RAW lokal Ch. ${ch.chapter_number} dihapus.`);
			await loadLocalForBook();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menghapus RAW lokal.', 'err');
		}
	}

	function stateBadgeClass(state: string): string {
		if (state === 'COMPLETED') return 'border-emerald-500/30 bg-emerald-500/10 text-emerald-300';
		if (state === 'FAILED') return 'border-rose-500/30 bg-rose-500/10 text-rose-300';
		return 'border-amber-500/30 bg-amber-500/10 text-amber-300';
	}

	let lastLoadedComicId = '';
	$effect(() => {
		const cid = comic.id;
		if (!cid || cid === lastLoadedComicId) return;
		lastLoadedComicId = cid;
		untrack(() => {
			loadSources();
			loadRawLinkAndChapters(cid);
			loadLocalForBook();
			loadTasks();
		});
	});

	$effect(() => {
		if (activeTaskCount === 0) return;
		const timer = setInterval(() => {
			loadTasks();
		}, 2500);
		return () => clearInterval(timer);
	});
</script>

<div class="space-y-4">
	<!-- Book-Locked Consistency Banner + Controls -->
	<div class="rounded-2xl border border-emerald-500/20 bg-[#101815]/80 p-4">
		<div class="flex flex-wrap items-center justify-between gap-3">
			<div class="flex items-start gap-3">
				<div class="mt-0.5 flex h-9 w-9 shrink-0 items-center justify-center rounded-xl border border-emerald-500/30 bg-emerald-500/10 text-emerald-300">
					<BookMarked class="h-4 w-4" />
				</div>
				<div>
					<div class="flex flex-wrap items-center gap-2">
						<h3 class="text-sm font-bold text-white">Downloader RAW Terikat ke Buku Ini</h3>
						<span class="rounded-full border border-emerald-500/30 bg-emerald-500/15 px-2 py-0.5 font-mono text-[10px] font-semibold text-emerald-300">
							MEMORY &amp; GLOSSARY TERKUNCI
						</span>
					</div>
					<p class="mt-1 text-xs text-zinc-400">
						Setiap chapter yang diunduh atau diterjemahkan dari sini otomatis masuk ke buku
						<strong class="text-zinc-100">{comic.title}</strong> (<span class="font-mono text-zinc-300">/{comic.slug}</span>), jadi istilah karakter, Kakak/Adik, dan memory selalu konsisten.
					</p>
				</div>
			</div>

			<div class="flex flex-wrap items-center gap-2">
				<label class="inline-flex cursor-pointer items-center gap-1.5 rounded-lg border border-white/10 bg-[#0B0B0D] px-2.5 py-1.5 text-[11px] text-zinc-200">
					<input
						type="checkbox"
						bind:checked={autoTranslate}
						class="h-3.5 w-3.5 rounded border-white/20 accent-[#E5484D]"
					/>
					<Sparkles class="h-3.5 w-3.5 text-[#E5484D]" />
					Auto-Terjemahkan
				</label>

				<select
					bind:value={downloadMode}
					class="rounded-lg border border-white/10 bg-[#0B0B0D] px-2.5 py-1.5 text-[11px] text-zinc-200 outline-none focus:border-[#E5484D]"
					title="Mode unduhan halaman"
				>
					<option value="original">Mode: Original</option>
					<option value="joined">Mode: Joined Strip</option>
				</select>
			</div>
		</div>
	</div>

	<!-- Active Download Progress for This Book -->
	{#if bookTasks.length > 0}
		<div class="rounded-2xl border border-white/[0.08] bg-[#131317] p-4">
			<div class="mb-2.5 flex items-center justify-between">
				<div class="flex items-center gap-2 text-xs font-semibold text-zinc-200">
					{#if activeTaskCount > 0}
						<Loader2 class="h-3.5 w-3.5 animate-spin text-amber-400" />
					{:else}
						<CheckCircle2 class="h-3.5 w-3.5 text-emerald-400" />
					{/if}
					Progres Unduhan Buku Ini ({bookTasks.length})
				</div>
				<button
					type="button"
					onclick={loadTasks}
					class="inline-flex items-center gap-1 rounded-md border border-white/10 bg-[#0B0B0D] px-2 py-1 text-[11px] text-zinc-400 hover:text-zinc-200"
				>
					<RefreshCw class="h-3 w-3" />
					Segarkan
				</button>
			</div>
			<div class="space-y-2">
				{#each bookTasks.slice(0, 6) as task (task.id)}
					<div class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-white/[0.06] bg-[#0B0B0D]/80 px-3 py-2 text-xs">
						<div class="min-w-0">
							<div class="flex flex-wrap items-center gap-2">
								<span class="font-mono font-bold text-white">Ch. {task.chapter}</span>
								<span class="rounded bg-white/[0.06] px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
									{task.source}
								</span>
								{#if task.auto_translate}
									<span class="rounded bg-[#E5484D]/15 px-1.5 py-0.5 text-[10px] text-[#FF8A8E]">
										Auto-TL
									</span>
								{/if}
							</div>
							{#if task.error}
								<p class="mt-0.5 text-[11px] text-rose-400">{task.error}</p>
							{:else if task.pages > 0}
								<p class="mt-0.5 text-[11px] text-zinc-500">
									{task.pages} halaman ({formatBytes(task.bytes)})
									{#if task.job_id}
										&middot; Sudah masuk antrean translasi buku ini
									{/if}
								</p>
							{/if}
						</div>
						<span class="inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 font-mono text-[10px] font-semibold {stateBadgeClass(task.state)}">
							{#if !['COMPLETED', 'FAILED'].includes(task.state)}
								<Loader2 class="h-3 w-3 animate-spin" />
							{/if}
							{task.state}
						</span>
					</div>
				{/each}
			</div>
		</div>
	{/if}

	{#if !configured}
		<div class="flex items-start gap-2.5 rounded-xl border border-amber-500/30 bg-amber-500/10 p-3.5 text-xs text-amber-200">
			<AlertCircle class="mt-0.5 h-4 w-4 shrink-0" />
			<div>
				<p class="font-semibold">Ryukomik RAW API belum terkonfigurasi di server.</p>
				<p class="mt-0.5 text-amber-200/80">
					Pastikan <code>RAW_API_URL</code> dan <code>RAW_API_KEY</code> tersedia di environment atau <code>raw.env</code>. RAW lokal di bawah tetap bisa dikirim ke antrean translasi.
				</p>
			</div>
		</div>
	{:else}
		<!-- Linked RAW Series Bar OR Search Form -->
		<div class="rounded-2xl border border-white/[0.08] bg-[#131317] p-4 space-y-4">
			{#if loadingLink}
				<div class="flex items-center gap-2 py-4 text-xs text-zinc-400">
					<Loader2 class="h-4 w-4 animate-spin text-[#E5484D]" />
					Memeriksa tautan sumber RAW untuk buku ini...
				</div>
			{:else if rawLink && !showSearchBox}
				<div class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-white/[0.08] bg-[#0B0B0D] p-3.5">
					<div class="flex items-center gap-3 min-w-0">
						<div class="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-sky-500/30 bg-sky-500/10 text-sky-300">
							<Link2 class="h-4 w-4" />
						</div>
						<div class="min-w-0">
							<div class="flex flex-wrap items-center gap-2">
								<span class="truncate text-xs font-bold text-white">{rawLink.raw_title}</span>
								<span class="rounded-md bg-white/[0.08] px-2 py-0.5 font-mono text-[10px] uppercase text-sky-300">
									{rawLink.source}
								</span>
							</div>
							<p class="mt-0.5 text-[11px] text-zinc-400">
								Tautan RAW tersimpan otomatis — setiap kali buku ini dibuka, daftar chapter terbaru langsung siap.
							</p>
						</div>
					</div>

					<div class="flex flex-wrap items-center gap-2">
						<button
							type="button"
							onclick={() => rawLink && fetchChaptersForLink(rawLink)}
							disabled={loadingChapters}
							class="inline-flex items-center gap-1.5 rounded-lg border border-white/10 bg-[#17171D] px-3 py-1.5 text-[11px] font-medium text-zinc-200 hover:bg-[#202029]"
						>
							<RefreshCw class="h-3.5 w-3.5 {loadingChapters ? 'animate-spin' : ''}" />
							Segarkan Ch
						</button>
						<button
							type="button"
							onclick={() => {
								showSearchBox = true;
								searchQuery = comic.title;
							}}
							class="inline-flex items-center gap-1.5 rounded-lg border border-white/10 bg-[#17171D] px-3 py-1.5 text-[11px] font-medium text-zinc-300 hover:text-white"
						>
							<Search class="h-3.5 w-3.5" />
							Ganti Sumber
						</button>
						<button
							type="button"
							onclick={unlinkRawSource}
							class="inline-flex items-center gap-1 rounded-lg border border-white/10 bg-[#17171D] px-2.5 py-1.5 text-[11px] text-zinc-400 hover:border-rose-500/40 hover:text-rose-300"
							title="Lepas tautan sumber RAW"
						>
							<Unlink class="h-3.5 w-3.5" />
						</button>
					</div>
				</div>
			{/if}

			{#if showSearchBox}
				<div class="space-y-3">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<div>
							<h4 class="text-xs font-semibold text-zinc-100">
								{rawLink ? 'Ganti Sumber RAW Buku Ini' : 'Tautkan Sumber RAW ke Buku Ini'}
							</h4>
							<p class="text-[11px] text-zinc-400">
								Cari judul di sumber RAW lalu klik hasil yang cocok — tautan akan tersimpan otomatis di buku ini.
							</p>
						</div>
						{#if rawLink}
							<button
								type="button"
								onclick={() => (showSearchBox = false)}
								class="text-xs text-zinc-400 hover:text-white"
							>
								Batal
							</button>
						{/if}
					</div>

					<form onsubmit={runSearch} class="flex flex-wrap items-center gap-2">
						<select
							bind:value={selectedSource}
							class="rounded-xl border border-white/10 bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						>
							{#each sources as src}
								<option value={src}>{src}</option>
							{/each}
						</select>
						<div class="relative min-w-[220px] flex-1">
							<Search class="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
							<input
								type="text"
								bind:value={searchQuery}
								placeholder="Cari judul komik..."
								class="w-full rounded-xl border border-white/10 bg-[#0B0B0D] py-2 pl-9 pr-3 text-xs text-zinc-100 placeholder-zinc-500 outline-none focus:border-[#E5484D]"
							/>
						</div>
						<button
							type="submit"
							disabled={searching || !searchQuery.trim()}
							class="inline-flex items-center gap-1.5 rounded-xl bg-[#E5484D] px-4 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A] disabled:opacity-50"
						>
							{#if searching}
								<Loader2 class="h-3.5 w-3.5 animate-spin" />
								Mencari...
							{:else}
								<Search class="h-3.5 w-3.5" />
								Cari RAW
							{/if}
						</button>
					</form>

					{#if searchResults.length > 0}
						<div class="max-h-64 space-y-1.5 overflow-y-auto pr-1">
							{#each searchResults as item (item.id)}
								<button
									type="button"
									onclick={() => linkAndSelectSeries(item)}
									class="flex w-full items-center justify-between gap-3 rounded-xl border border-white/[0.07] bg-[#0B0B0D] px-3.5 py-2.5 text-left transition hover:border-[#E5484D]/50 hover:bg-[#171317]"
								>
									<div class="min-w-0">
										<p class="truncate text-xs font-semibold text-zinc-100">{item.title}</p>
										<p class="mt-0.5 font-mono text-[10px] text-zinc-500">
											{item.source || selectedSource} &middot; Klik untuk tautkan ke buku ini
										</p>
									</div>
									<span class="inline-flex shrink-0 items-center gap-1 rounded-lg bg-[#E5484D]/15 px-2.5 py-1 text-[11px] font-semibold text-[#FF8A8E]">
										<Link2 class="h-3 w-3" />
										Tautkan
									</span>
								</button>
							{/each}
						</div>
					{/if}
				</div>
			{/if}

			<!-- Quick Chapter Input (1-click by chapter number) -->
			<form
				onsubmit={submitQuickDownload}
				class="flex flex-wrap items-center gap-2 border-t border-white/[0.06] pt-3"
			>
				<span class="text-[11px] font-medium text-zinc-400">Unduh Cepat No. Ch:</span>
				<input
					type="text"
					bind:value={quickChapter}
					placeholder="mis. 28 atau latest"
					class="w-40 rounded-lg border border-white/10 bg-[#0B0B0D] px-2.5 py-1.5 font-mono text-xs text-white placeholder-zinc-500 outline-none focus:border-[#E5484D]"
				/>
				<button
					type="submit"
					disabled={submittingQuick || !quickChapter.trim()}
					class="inline-flex items-center gap-1.5 rounded-lg border border-white/12 bg-[#1A1A22] px-3 py-1.5 text-xs font-semibold text-zinc-100 hover:bg-[#23232E] disabled:opacity-50"
				>
					{#if submittingQuick}
						<Loader2 class="h-3.5 w-3.5 animate-spin" />
					{:else}
						<Download class="h-3.5 w-3.5 text-[#E5484D]" />
					{/if}
					{autoTranslate ? 'Unduh & TL' : 'Unduh RAW'}
				</button>
			</form>
		</div>

		<!-- Remote Chapters List for Linked Series -->
		{#if rawLink}
			<div class="rounded-2xl border border-white/[0.08] bg-[#131317] p-4">
				<div class="mb-3 flex flex-wrap items-center justify-between gap-2">
					<div class="flex items-center gap-2">
						<Globe class="h-4 w-4 text-[#E5484D]" />
						<h4 class="text-xs font-bold text-white">
							Chapter Tersedia di {rawLink.source}
						</h4>
						<span class="rounded-md bg-white/[0.06] px-2 py-0.5 font-mono text-[10px] text-zinc-400">
							{remoteChapters.length}
						</span>
					</div>

					{#if remoteChapters.length > 0}
						<div class="flex flex-wrap items-center gap-2">
							<input
								type="text"
								bind:value={chapterFilter}
								placeholder="Filter no. ch..."
								class="w-32 rounded-lg border border-white/10 bg-[#0B0B0D] px-2.5 py-1 text-xs text-zinc-200 placeholder-zinc-500 outline-none focus:border-[#E5484D]"
							/>
							<button
								type="button"
								onclick={selectLatestFiveUntranslated}
								class="rounded-lg border border-white/10 bg-[#0B0B0D] px-2.5 py-1 text-[11px] text-zinc-300 hover:text-white"
							>
								Pilih 5 Belum TL
							</button>
							{#if selectedChapterIds.length > 0}
								<button
									type="button"
									onclick={downloadSelectedChapters}
									class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-3 py-1 text-xs font-semibold text-white hover:bg-[#F2555A]"
								>
									<Download class="h-3.5 w-3.5" />
									{autoTranslate ? 'Unduh & TL' : 'Unduh'} ({selectedChapterIds.length})
								</button>
							{/if}
						</div>
					{/if}
				</div>

				{#if loadingChapters}
					<div class="flex items-center justify-center gap-2 py-10 text-xs text-zinc-400">
						<Loader2 class="h-4 w-4 animate-spin text-[#E5484D]" />
						Mengambil daftar chapter terbaru dari {rawLink.source}...
					</div>
				{:else if filteredRemoteChapters.length === 0}
					<p class="py-8 text-center text-xs text-zinc-500">
						Tidak ada chapter ditemukan untuk filter ini.
					</p>
				{:else}
					<div class="max-h-[420px] space-y-1.5 overflow-y-auto pr-1">
						{#each filteredRemoteChapters as ch (ch.id)}
							{@const chNum = extractChapterNumber(ch)}
							{@const norm = normalizeChapterNum(chNum)}
							{@const alreadyTranslated = translatedChapterSet.has(norm)}
							{@const localEntry = localChapterMap.get(norm)}
							{@const checked = selectedChapterIds.includes(ch.id)}
							<div class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-white/[0.06] bg-[#0B0B0D]/80 px-3 py-2.5 hover:border-white/12">
								<div class="flex min-w-0 items-center gap-2.5">
									<button
										type="button"
										onclick={() => toggleChapterSelection(ch.id)}
										class="shrink-0 text-zinc-400 hover:text-white"
									>
										{#if checked}
											<CheckSquare class="h-4 w-4 text-[#E5484D]" />
										{:else}
											<Square class="h-4 w-4" />
										{/if}
									</button>
									<div class="min-w-0">
										<div class="flex flex-wrap items-center gap-2">
											<span class="font-mono text-xs font-bold text-white">Ch. {chNum}</span>
											{#if ch.language}
												<span class="rounded bg-white/[0.07] px-1.5 py-0.5 font-mono text-[10px] uppercase text-zinc-400">
													{ch.language}
												</span>
											{/if}
											{#if alreadyTranslated}
												<span class="rounded-full border border-emerald-500/30 bg-emerald-500/12 px-2 py-0.5 text-[10px] font-semibold text-emerald-300">
													Sudah di Buku
												</span>
											{/if}
											{#if localEntry}
												<span class="rounded-full border border-sky-500/30 bg-sky-500/12 px-2 py-0.5 text-[10px] font-semibold text-sky-300">
													RAW Lokal ({localEntry.page_count} hal)
												</span>
											{/if}
										</div>
										{#if ch.title && ch.title !== chNum}
											<p class="mt-0.5 truncate text-[11px] text-zinc-500">{ch.title}</p>
										{/if}
									</div>
								</div>

								<div class="flex items-center gap-1.5">
									{#if localEntry}
										<button
											type="button"
											disabled={!!enqueueingKey}
											onclick={() => enqueueLocalToThisBook(localEntry)}
											class="inline-flex items-center gap-1 rounded-lg border border-sky-500/30 bg-sky-500/15 px-2.5 py-1.5 text-[11px] font-semibold text-sky-200 hover:bg-sky-500/25 disabled:opacity-50"
										>
											{#if enqueueingKey === `${localFolder?.slug}/${localEntry.name}`}
												<Loader2 class="h-3 w-3 animate-spin" />
											{:else}
												<Play class="h-3 w-3" />
											{/if}
											TL dari Lokal
										</button>
									{/if}
									<button
										type="button"
										onclick={() => downloadChapter(ch)}
										class="inline-flex items-center gap-1 rounded-lg bg-[#E5484D] px-2.5 py-1.5 text-[11px] font-semibold text-white transition hover:bg-[#F2555A]"
									>
										<Download class="h-3 w-3" />
										{autoTranslate ? 'Unduh & TL' : 'Unduh'}
									</button>
								</div>
							</div>
						{/each}
					</div>
				{/if}
			</div>
		{/if}
	{/if}

	<!-- Local RAWs Already Downloaded for This Book -->
	<div class="rounded-2xl border border-white/[0.08] bg-[#131317] p-4">
		<div class="mb-3 flex items-center justify-between gap-2">
			<div class="flex items-center gap-2">
				<FolderDown class="h-4 w-4 text-sky-400" />
				<h4 class="text-xs font-bold text-white">RAW Lokal Tersimpan untuk Buku Ini</h4>
				<span class="rounded-md bg-white/[0.06] px-2 py-0.5 font-mono text-[10px] text-zinc-400">
					{localFolder?.chapters.length ?? 0}
				</span>
			</div>
			<button
				type="button"
				onclick={loadLocalForBook}
				disabled={loadingLocal}
				class="inline-flex items-center gap-1 rounded-lg border border-white/10 bg-[#0B0B0D] px-2.5 py-1 text-[11px] text-zinc-300 hover:text-white"
			>
				<RefreshCw class="h-3 w-3 {loadingLocal ? 'animate-spin' : ''}" />
				Muat Ulang
			</button>
		</div>

		{#if !localFolder || localFolder.chapters.length === 0}
			<p class="py-4 text-center text-xs text-zinc-500">
				Belum ada folder RAW lokal untuk <span class="font-mono text-zinc-400">{comic.slug}</span>. Unduh chapter dari sumber di atas untuk menyimpannya di sini.
			</p>
		{:else}
			<div class="space-y-1.5">
				{#each localFolder.chapters as ch (ch.name)}
					{@const key = `${localFolder.slug}/${ch.name}`}
					{@const alreadyTranslated = translatedChapterSet.has(normalizeChapterNum(ch.chapter_number))}
					<div class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-white/[0.06] bg-[#0B0B0D]/80 px-3.5 py-2.5">
						<div class="flex flex-wrap items-center gap-2.5 text-xs">
							<span class="rounded-lg bg-white/[0.06] px-2 py-1 font-mono font-bold text-white">
								Ch. {ch.chapter_number}
							</span>
							<span class="text-zinc-400">
								{ch.page_count} halaman &middot; {formatBytes(ch.total_bytes)}
							</span>
							{#if alreadyTranslated}
								<span class="rounded-full border border-emerald-500/30 bg-emerald-500/12 px-2 py-0.5 text-[10px] font-semibold text-emerald-300">
									Sudah di Buku
								</span>
							{/if}
						</div>

						<div class="flex items-center gap-2">
							<button
								type="button"
								disabled={!!enqueueingKey}
								onclick={() => enqueueLocalToThisBook(ch)}
								class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-3 py-1.5 text-xs font-semibold text-white transition hover:bg-[#F2555A] disabled:opacity-50"
							>
								{#if enqueueingKey === key}
									<Loader2 class="h-3.5 w-3.5 animate-spin" />
									Mengirim...
								{:else}
									<Play class="h-3.5 w-3.5" />
									Terjemahkan ke Buku Ini
								{/if}
							</button>
							<button
								type="button"
								onclick={() => deleteLocalChapter(ch)}
								class="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-xs transition {confirmDeleteKey ===
								key
									? 'border-rose-500 bg-rose-500/20 text-rose-200'
									: 'border-white/10 bg-[#141419] text-zinc-400 hover:border-rose-500/40 hover:text-rose-300'}"
								title="Hapus folder RAW lokal ini"
							>
								<Trash2 class="h-3.5 w-3.5" />
								{#if confirmDeleteKey === key}
									Yakin?
								{/if}
							</button>
						</div>
					</div>
				{/each}
			</div>
		{/if}
	</div>
</div>
