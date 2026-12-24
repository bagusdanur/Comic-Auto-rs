<script lang="ts">
	import {
		BookOpen,
		Plus,
		ArrowLeft,
		BookMarked,
		Maximize2,
		Download,
		PenSquare,
		Trash2,
		Pencil,
		Check,
		X,
		Search,
		UploadCloud,
		FileImage,
		Loader2,
		ArrowUpDown,
		FolderPlus,
		Play,
		Sparkles,
		Layers,
		Languages
	} from 'lucide-svelte';
	import StatusBadge from './StatusBadge.svelte';
	import BookDownloaderPanel from './BookDownloaderPanel.svelte';
	import { apiFetch, formatRelativeTime, type Comic, type Chapter, type Job } from '$lib/api';

	let {
		comics,
		jobs,
		openBookId = null,
		resetSignal = 0,
		onConsumedBookId,
		onRefresh,
		onOpenCreateComic,
		onOpenMergedReader,
		onOpenReader,
		onOpenEditor,
		onOpenMemory,
		onNotify
	}: {
		comics: Comic[];
		jobs: Job[];
		openBookId?: string | null;
		resetSignal?: number;
		onConsumedBookId?: () => void;
		onRefresh: () => Promise<void>;
		onOpenCreateComic: () => void;
		onOpenMergedReader: (ch: { title: string; titleSlug: string; chapter: string }) => void;
		onOpenReader: (job: Job) => void;
		onOpenEditor: (jobId: string, pageId?: string) => void;
		onOpenMemory: (target: { title: string; slug: string; comicId?: string }) => void;
		onNotify: (msg: string, kind?: 'ok' | 'err') => void;
	} = $props();

	// Shelf filter & sort state
	let searchQuery = $state('');
	let categoryFilter = $state<'all' | 'manhwa' | 'manga' | 'manhua'>('all');
	let sortBy = $state<'recent' | 'title' | 'chapters'>('recent');

	// Opened Book state
	let selectedComicId = $state<string | null>(null);
	let bookSubTab = $state<'chapters' | 'downloader'>('chapters');
	let chapters = $state<Chapter[]>([]);
	let loadingChapters = $state(false);
	let chapterSortDesc = $state(true);

	// Track broken cover URLs gracefully
	let brokenCovers = $state<Record<string, boolean>>({});

	// Rename & delete book state
	let renamingBook = $state(false);
	let renameValue = $state('');
	let confirmDeleteBook = $state(false);
	let confirmDeleteChapterId = $state<string | null>(null);

	// Empty chapter slot inline form
	let showEmptyChapterForm = $state(false);
	let emptyChapterNum = $state('');

	// "+ Kerjakan Chapter" Upload Modal state
	let showUploadModal = $state(false);
	let uploadChapter = $state('1');
	let uploadMode = $state<'translate' | 'clean_only'>('translate');
	let uploadRawMode = $state<'original' | 'joined'>('original');
	let uploadFiles = $state<File[]>([]);
	let uploadDragging = $state(false);
	let uploading = $state(false);
	let uploadFileInput: HTMLInputElement | null = $state(null);

	let selectedComic = $derived(comics.find((c) => c.id === selectedComicId) ?? null);

	function normKey(s: string): string {
		return s.toLowerCase().replace(/[^a-z0-9]/g, '');
	}

	function jobBelongsToComic(job: Job, comic: Comic): boolean {
		if (job.options?.comic_id && job.options.comic_id === comic.id) return true;
		const jSlug = job.options?.title_slug || job.options?.comic_title || '';
		return jSlug !== '' && normKey(jSlug) === normKey(comic.slug || comic.title);
	}

	// Active jobs per comic for shelf live indicator & book detail progress strip
	let activeJobsByComic = $derived.by(() => {
		const map: Record<string, Job[]> = {};
		for (const j of jobs) {
			if (j.status !== 'PROCESSING' && j.status !== 'QUEUED' && j.status !== 'WAITING_RESOURCE') {
				continue;
			}
			for (const c of comics) {
				if (jobBelongsToComic(j, c)) {
					if (!map[c.id]) map[c.id] = [];
					map[c.id].push(j);
					break;
				}
			}
		}
		return map;
	});

	let selectedBookActiveJobs = $derived(
		selectedComic ? activeJobsByComic[selectedComic.id] ?? [] : []
	);

	// Filtered & sorted comics for the shelf
	let filteredComics = $derived.by(() => {
		const q = searchQuery.trim().toLowerCase();
		const list = comics.filter((c) => {
			if (categoryFilter !== 'all' && (c.category || 'manhwa').toLowerCase() !== categoryFilter) {
				return false;
			}
			if (q && !c.title.toLowerCase().includes(q) && !c.slug.toLowerCase().includes(q)) {
				return false;
			}
			return true;
		});

		list.sort((a, b) => {
			if (sortBy === 'title') return a.title.localeCompare(b.title);
			if (sortBy === 'chapters') return (b.chapter_count || 0) - (a.chapter_count || 0);
			return (b.updated_at || b.created_at || 0) - (a.updated_at || a.created_at || 0);
		});
		return list;
	});

	let totalChaptersCount = $derived(
		comics.reduce((acc, c) => acc + (c.chapter_count || 0), 0)
	);

	let displayedChapters = $derived.by(() => {
		const list = [...chapters];
		if (!chapterSortDesc) list.reverse();
		return list;
	});

	// React to parent requesting a specific book (e.g., right after creating a new comic)
	$effect(() => {
		if (openBookId) {
			const target = comics.find((c) => c.id === openBookId);
			if (target) {
				openBook(target);
				onConsumedBookId?.();
			}
		}
	});

	// React to clicking brand/Rak Komik tab while already in Book Detail
	let lastReset = 0;
	$effect(() => {
		if (resetSignal !== lastReset) {
			lastReset = resetSignal;
			closeBook();
		}
	});

	// Refresh opened book chapters when job status transitions (e.g. PROCESSING -> COMPLETED)
	let prevJobSig = '';
	$effect(() => {
		const sig = jobs
			.slice(0, 12)
			.map((j) => `${j.id}:${j.status}`)
			.join('|');
		if (selectedComicId && prevJobSig && sig !== prevJobSig) {
			loadChapters(selectedComicId, true);
		}
		prevJobSig = sig;
	});

	async function loadChapters(comicId: string, silent = false) {
		if (!silent) loadingChapters = true;
		try {
			chapters = await apiFetch<Chapter[]>(`/comics/${comicId}/chapters`);
		} catch (err) {
			if (!silent) {
				onNotify(err instanceof Error ? err.message : 'Gagal memuat daftar chapter.', 'err');
			}
		} finally {
			if (!silent) loadingChapters = false;
		}
	}

	async function openBook(comic: Comic) {
		selectedComicId = comic.id;
		bookSubTab = 'chapters';
		renamingBook = false;
		confirmDeleteBook = false;
		confirmDeleteChapterId = null;
		showEmptyChapterForm = false;
		await loadChapters(comic.id);
	}

	function closeBook() {
		selectedComicId = null;
		bookSubTab = 'chapters';
		chapters = [];
		renamingBook = false;
		confirmDeleteBook = false;
		showUploadModal = false;
	}

	function suggestNextChapter(): string {
		let maxNum = 0;
		for (const ch of chapters) {
			const m = String(ch.number || '').match(/^(\d+)/);
			if (m) {
				const n = parseInt(m[1], 10);
				if (n > maxNum) maxNum = n;
			}
		}
		return maxNum > 0 ? String(maxNum + 1) : '1';
	}

	function openChapterUploadModal() {
		uploadChapter = suggestNextChapter();
		uploadMode = 'translate';
		uploadRawMode = 'original';
		uploadFiles = [];
		showUploadModal = true;
	}

	function addUploadFiles(list: FileList | null) {
		if (!list) return;
		uploadFiles = [...uploadFiles, ...Array.from(list)];
	}

	function removeUploadFile(idx: number) {
		uploadFiles = uploadFiles.filter((_, i) => i !== idx);
	}

	async function submitChapterJob() {
		if (!selectedComic) return;
		if (!uploadFiles.length) {
			onNotify('Pilih minimal 1 gambar raw atau file ZIP terlebih dahulu.', 'err');
			return;
		}
		uploading = true;
		try {
			const fd = new FormData();
			for (const f of uploadFiles) fd.append('files', f, f.name);
			fd.append('title', selectedComic.title);
			fd.append('chapter', uploadChapter.trim() || '1');
			fd.append('provider', '9router');
			fd.append('rawMode', uploadRawMode);
			if (uploadMode === 'clean_only') fd.append('cleanOnly', '1');
			fd.append('comicId', selectedComic.id);

			const created = await apiFetch<Job>('/jobs', { method: 'POST', body: fd });
			showUploadModal = false;
			uploadFiles = [];
			if (uploadFileInput) uploadFileInput.value = '';
			onNotify(`Chapter ${uploadChapter.trim() || '1'} masuk antrean (${created.id.slice(0, 8)}).`);
			await onRefresh();
			await loadChapters(selectedComic.id, true);
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memulai chapter baru.', 'err');
		} finally {
			uploading = false;
		}
	}

	async function createEmptyChapter() {
		if (!selectedComic || !emptyChapterNum.trim()) return;
		try {
			await apiFetch(`/comics/${selectedComic.id}/chapters`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ number: emptyChapterNum.trim() })
			});
			emptyChapterNum = '';
			showEmptyChapterForm = false;
			onNotify('Slot chapter baru ditambahkan.');
			await loadChapters(selectedComic.id);
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menambah chapter.', 'err');
		}
	}

	async function saveBookRename() {
		if (!selectedComic || !renameValue.trim()) return;
		try {
			await apiFetch(`/comics/${selectedComic.id}`, {
				method: 'PATCH',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ title: renameValue.trim() })
			});
			renamingBook = false;
			onNotify('Judul buku diperbarui.');
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal mengubah judul.', 'err');
		}
	}

	async function deleteOpenedBook() {
		if (!selectedComic) return;
		const title = selectedComic.title;
		const id = selectedComic.id;
		try {
			await apiFetch(`/comics/${id}`, { method: 'DELETE' });
			closeBook();
			onNotify(`Buku "${title}" dihapus dari rak.`);
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menghapus buku.', 'err');
		}
	}

	async function deleteChapter(ch: Chapter) {
		if (!selectedComic) return;
		if (ch.id.startsWith('virtual:')) {
			onNotify('Chapter ini berasal dari job; hapus lewat tab Antrean jika ingin menghapus.', 'err');
			confirmDeleteChapterId = null;
			return;
		}
		try {
			await apiFetch(`/chapters/${ch.id}`, { method: 'DELETE' });
			confirmDeleteChapterId = null;
			onNotify(`Chapter ${ch.number} dihapus.`);
			await loadChapters(selectedComic.id);
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menghapus chapter.', 'err');
		}
	}

	function initialsFor(title: string): string {
		const parts = title.trim().split(/\s+/).filter(Boolean);
		if (parts.length === 0) return 'RK';
		if (parts.length === 1) return parts[0].slice(0, 2).toUpperCase();
		return (parts[0][0] + parts[1][0]).toUpperCase();
	}

	function coverTone(category: string): string {
		switch ((category || '').toLowerCase()) {
			case 'manga':
				return 'from-[#222229] via-[#15151A] to-[#0D0D11]';
			case 'manhua':
				return 'from-[#2A1C19] via-[#181314] to-[#0E0C0E]';
			default:
				return 'from-[#29171B] via-[#161318] to-[#0D0D11]';
		}
	}

	let savingRawLang = $state(false);

	function rawLangBadge(lang?: string): string | null {
		switch ((lang || 'auto').toLowerCase()) {
			case 'ko':
				return 'KR';
			case 'ja':
				return 'JP';
			case 'zh':
				return 'ZH';
			case 'en':
				return 'EN';
			default:
				return null;
		}
	}

	async function updateBookRawLanguage(lang: string) {
		if (!selectedComic || savingRawLang) return;
		savingRawLang = true;
		try {
			await apiFetch(`/comics/${selectedComic.id}`, {
				method: 'PATCH',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ raw_language: lang })
			});
			const labels: Record<string, string> = {
				auto: 'Auto (EN / ZH)',
				en: 'English (EN)',
				ko: 'Korea (KR · Hangul)',
				ja: 'Jepang (JP · Vertikal RTL)',
				zh: 'Cina (ZH · Hanzi)'
			};
			onNotify(`Bahasa RAW buku diubah ke ${labels[lang] || lang}.`);
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal mengubah bahasa RAW buku.', 'err');
		} finally {
			savingRawLang = false;
		}
	}

	function coverUrl(comic: Comic): string {
		return `/api/comics/${comic.id}/cover?v=${Math.floor(comic.updated_at || comic.created_at || 0)}`;
	}
</script>

{#if !selectedComic}
	<!-- ======================================================================= -->
	<!-- VIEW 1: COMIC BOOKSHELF (RAK KOMIK)                                     -->
	<!-- ======================================================================= -->
	<div class="space-y-6">
		<!-- Editorial Shelf Header -->
		<div class="flex flex-col gap-4 border-b border-white/[0.07] pb-6 md:flex-row md:items-end md:justify-between">
			<div>
				<p class="font-mono text-[11px] font-medium tracking-[0.16em] text-[#E5484D] uppercase">
					Perpustakaan Studio
				</p>
				<h1 class="mt-1 text-2xl font-extrabold tracking-tight text-white sm:text-3xl">
					Rak Komik
				</h1>
				<p class="mt-1.5 text-sm text-zinc-400">
					{comics.length} buku komik tersimpan &middot; {totalChaptersCount} chapter siap baca &amp; edit. Klik buku untuk membuka daftar chapter.
				</p>
			</div>

			<div class="flex flex-wrap items-center gap-2.5">
				<button
					type="button"
					onclick={onOpenCreateComic}
					class="inline-flex items-center gap-2 rounded-xl bg-[#E5484D] px-4 py-2.5 text-xs font-semibold text-white transition hover:bg-[#F2555A]"
				>
					<Plus class="h-4 w-4" />
					Buku Komik Baru
				</button>
			</div>
		</div>

		<!-- Filter & Search Bar -->
		<div class="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
			<div class="relative flex-1 sm:max-w-sm">
				<Search class="pointer-events-none absolute top-1/2 left-3.5 h-4 w-4 -translate-y-1/2 text-zinc-500" />
				<input
					bind:value={searchQuery}
					placeholder="Cari judul buku komik..."
					class="w-full rounded-xl border border-white/[0.08] bg-[#131317] py-2.5 pr-4 pl-10 text-xs text-white placeholder-zinc-500 outline-none transition focus:border-[#E5484D]/70"
				/>
			</div>

			<div class="flex flex-wrap items-center gap-2">
				<!-- Category Filter -->
				<div class="flex items-center rounded-xl border border-white/[0.08] bg-[#131317] p-1 text-xs">
					{#each [
						{ id: 'all', label: 'Semua' },
						{ id: 'manhwa', label: 'Manhwa' },
						{ id: 'manga', label: 'Manga' },
						{ id: 'manhua', label: 'Manhua' }
					] as cat}
						<button
							type="button"
							onclick={() => (categoryFilter = cat.id as typeof categoryFilter)}
							class="rounded-lg px-2.5 py-1 text-[11px] font-semibold transition {categoryFilter === cat.id
								? 'bg-[#23232C] text-white'
								: 'text-zinc-400 hover:text-zinc-200'}"
						>
							{cat.label}
						</button>
					{/each}
				</div>

				<!-- Sort -->
				<select
					bind:value={sortBy}
					aria-label="Urutkan buku"
					class="rounded-xl border border-white/[0.08] bg-[#131317] px-3 py-2 text-[11px] font-semibold text-zinc-300 outline-none focus:border-[#E5484D]/70"
				>
					<option value="recent">Terbaru</option>
					<option value="title">Judul A–Z</option>
					<option value="chapters">Chapter Terbanyak</option>
				</select>
			</div>
		</div>

		<!-- Bookshelf Grid -->
		{#if filteredComics.length === 0 && comics.length === 0}
			<div class="flex flex-col items-center justify-center rounded-2xl border border-dashed border-white/12 bg-[#131317]/60 px-6 py-20 text-center">
				<div class="flex h-14 w-14 items-center justify-center rounded-2xl bg-[#E5484D]/12 text-[#E5484D]">
					<BookOpen class="h-7 w-7" />
				</div>
				<h2 class="mt-4 text-base font-bold text-white">Rak Komik Masih Kosong</h2>
				<p class="mt-1 max-w-sm text-xs leading-relaxed text-zinc-400">
					Tambahkan buku komik pertama untuk mulai mengatur chapter, memory karakter, dan terjemahan otomatis.
				</p>
				<button
					type="button"
					onclick={onOpenCreateComic}
					class="mt-5 inline-flex items-center gap-2 rounded-xl bg-[#E5484D] px-4 py-2.5 text-xs font-semibold text-white hover:bg-[#F2555A]"
				>
					<Plus class="h-4 w-4" />
					Tambah Buku Pertama
				</button>
			</div>
		{:else if filteredComics.length === 0}
			<div class="rounded-2xl border border-white/[0.07] bg-[#131317] px-6 py-14 text-center">
				<p class="text-sm font-medium text-zinc-300">Tidak ada buku yang cocok dengan pencarian.</p>
				<button
					type="button"
					onclick={() => {
						searchQuery = '';
						categoryFilter = 'all';
					}}
					class="mt-3 text-xs font-semibold text-[#E5484D] hover:underline"
				>
					Reset filter
				</button>
			</div>
		{:else}
			<div class="grid grid-cols-2 gap-4 sm:grid-cols-3 sm:gap-5 md:grid-cols-4 lg:grid-cols-5">
				{#each filteredComics as comic (comic.id)}
					{@const activeJobs = activeJobsByComic[comic.id] ?? []}
					{@const showImg = comic.has_cover && !brokenCovers[comic.id]}
					<button
						type="button"
						onclick={() => openBook(comic)}
						class="comic-book-card group relative flex aspect-[3/4] flex-col overflow-hidden rounded-2xl border border-white/[0.09] bg-[#131317] text-left focus:outline-none focus-visible:ring-2 focus-visible:ring-[#E5484D]"
					>
						<!-- Artwork or Typographic Editorial Cover -->
						{#if showImg}
							<img
								src={coverUrl(comic)}
								alt={comic.title}
								loading="lazy"
								onerror={() => (brokenCovers = { ...brokenCovers, [comic.id]: true })}
								class="absolute inset-0 h-full w-full object-cover object-top transition duration-500 ease-out group-hover:scale-[1.04]"
							/>
						{:else}
							<div class="absolute inset-0 bg-gradient-to-br {coverTone(comic.category)}">
								<div class="flex h-full w-full flex-col items-center justify-center pb-12">
									<span class="font-mono text-4xl font-extrabold tracking-tighter text-white/[0.11] select-none">
										{initialsFor(comic.title)}
									</span>
								</div>
							</div>
						{/if}

						<!-- Physical Book Spine Highlight -->
						<div class="comic-spine-highlight pointer-events-none absolute inset-0"></div>

						<!-- Subtle Top & Bottom Editorial Scrim -->
						<div class="pointer-events-none absolute inset-x-0 top-0 h-20 bg-gradient-to-b from-black/75 via-black/30 to-transparent"></div>
						<div class="pointer-events-none absolute inset-x-0 bottom-0 h-44 bg-gradient-to-t from-[#09090B] via-[#09090B]/88 to-transparent"></div>

						<!-- Top Row Badges -->
						<div class="relative z-10 flex items-center justify-between gap-2 p-3">
							<div class="flex items-center gap-1.5">
								<span class="rounded-md border border-white/15 bg-black/55 px-2 py-0.5 font-mono text-[10px] font-semibold tracking-wider text-zinc-200 uppercase backdrop-blur-md">
									{comic.category || 'manhwa'}
								</span>
								{#if rawLangBadge(comic.raw_language)}
									<span class="rounded-md border border-amber-400/35 bg-amber-500/20 px-1.5 py-0.5 font-mono text-[10px] font-bold tracking-wider text-amber-200 uppercase backdrop-blur-md">
										{rawLangBadge(comic.raw_language)}
									</span>
								{/if}
							</div>

							{#if activeJobs.length > 0}
								<span class="inline-flex items-center gap-1 rounded-md bg-sky-500/90 px-2 py-0.5 font-mono text-[10px] font-bold text-white shadow-sm">
									<Loader2 class="h-2.5 w-2.5 animate-spin" />
									PROSES
								</span>
							{:else}
								<span class="rounded-md border border-white/12 bg-black/55 px-2 py-0.5 font-mono text-[10px] font-semibold text-zinc-200 backdrop-blur-md">
									{comic.chapter_count || 0} Ch
								</span>
							{/if}
						</div>

						<!-- Bottom Title & Meta -->
						<div class="relative z-10 mt-auto p-3.5">
							<h2 class="line-clamp-2 text-[14px] leading-snug font-bold tracking-tight text-white transition group-hover:text-[#FF8A8E]">
								{comic.title}
							</h2>
							<div class="mt-2 flex items-center justify-between gap-2 text-[11px] text-zinc-400">
								<span class="truncate">
									{comic.updated_at ? formatRelativeTime(comic.updated_at) : 'Baru dibuat'}
								</span>
								<span class="shrink-0 font-mono text-[10px] font-semibold text-zinc-300 opacity-0 transition group-hover:opacity-100">
									Buka &rarr;
								</span>
							</div>
						</div>
					</button>
				{/each}

				<!-- Trailing "+ Buku Komik Baru" Physical Slot Card -->
				<button
					type="button"
					onclick={onOpenCreateComic}
					class="group flex aspect-[3/4] flex-col items-center justify-center gap-3 rounded-2xl border border-dashed border-white/14 bg-[#111115] p-5 text-center transition hover:border-[#E5484D]/60 hover:bg-[#161317]"
				>
					<div class="flex h-12 w-12 items-center justify-center rounded-2xl border border-white/10 bg-[#191920] text-zinc-400 transition group-hover:border-[#E5484D]/40 group-hover:bg-[#E5484D]/15 group-hover:text-[#E5484D]">
						<Plus class="h-5 w-5" />
					</div>
					<div>
						<div class="text-xs font-bold text-zinc-200 group-hover:text-white">Buku Komik Baru</div>
						<div class="mt-1 text-[11px] text-zinc-500">Tambah judul baru ke rak</div>
					</div>
				</button>
			</div>
		{/if}
	</div>
{:else}
	<!-- ======================================================================= -->
	<!-- VIEW 2: OPENED COMIC BOOK DETAIL (CHAPTER LIST + ACTIONS)               -->
	<!-- ======================================================================= -->
	{@const showHeroImg = selectedComic.has_cover && !brokenCovers[selectedComic.id]}
	<div class="space-y-6">
		<!-- Breadcrumb & Secondary Book Actions -->
		<div class="flex flex-wrap items-center justify-between gap-3">
			<button
				type="button"
				onclick={closeBook}
				class="inline-flex items-center gap-2 rounded-xl border border-white/[0.08] bg-[#131317] px-3.5 py-2 text-xs font-semibold text-zinc-300 transition hover:border-white/16 hover:text-white"
			>
				<ArrowLeft class="h-3.5 w-3.5" />
				Kembali ke Rak Komik
			</button>

			<div class="flex items-center gap-2">
				{#if !renamingBook}
					<button
						type="button"
						onclick={() => {
							renamingBook = true;
							renameValue = selectedComic.title;
						}}
						class="inline-flex items-center gap-1.5 rounded-xl border border-white/[0.08] bg-[#131317] px-3 py-2 text-xs font-medium text-zinc-300 transition hover:bg-[#1B1B22] hover:text-white"
					>
						<Pencil class="h-3.5 w-3.5" />
						Ganti Judul
					</button>
				{/if}

				{#if confirmDeleteBook}
					<div class="flex items-center gap-1.5 rounded-xl border border-[#E5484D]/40 bg-[#1F1215] px-2.5 py-1.5 text-xs">
						<span class="text-rose-200">Hapus buku?</span>
						<button
							type="button"
							onclick={deleteOpenedBook}
							class="rounded-lg bg-[#E5484D] px-2.5 py-1 text-[11px] font-semibold text-white hover:bg-[#F2555A]"
						>
							Ya, Hapus
						</button>
						<button
							type="button"
							onclick={() => (confirmDeleteBook = false)}
							class="rounded-lg px-2 py-1 text-[11px] text-zinc-400 hover:text-white"
						>
							Batal
						</button>
					</div>
				{:else}
					<button
						type="button"
						onclick={() => (confirmDeleteBook = true)}
						class="inline-flex items-center gap-1.5 rounded-xl border border-white/[0.08] bg-[#131317] px-3 py-2 text-xs font-medium text-zinc-400 transition hover:border-[#E5484D]/40 hover:text-[#E5484D]"
					>
						<Trash2 class="h-3.5 w-3.5" />
						Hapus Buku
					</button>
				{/if}
			</div>
		</div>

		<!-- Book Hero Header -->
		<section class="relative overflow-hidden rounded-2xl border border-white/[0.08] bg-[#131317] p-5 sm:p-7">
			<div class="flex flex-col gap-6 sm:flex-row sm:items-start">
				<!-- Physical Book Cover -->
				<div class="comic-book-card relative h-56 w-42 shrink-0 overflow-hidden rounded-xl border border-white/12 bg-[#0E0E12] sm:h-64 sm:w-48">
					{#if showHeroImg}
						<img
							src={coverUrl(selectedComic)}
							alt={selectedComic.title}
							onerror={() => (brokenCovers = { ...brokenCovers, [selectedComic.id]: true })}
							class="h-full w-full object-cover object-top"
						/>
					{:else}
						<div class="flex h-full w-full items-center justify-center bg-gradient-to-br {coverTone(selectedComic.category)}">
							<span class="font-mono text-4xl font-extrabold text-white/15">
								{initialsFor(selectedComic.title)}
							</span>
						</div>
					{/if}
					<div class="comic-spine-highlight pointer-events-none absolute inset-0"></div>
				</div>

				<!-- Book Info & Primary CTAs -->
				<div class="flex min-w-0 flex-1 flex-col justify-between">
					<div>
						<div class="flex flex-wrap items-center gap-2">
							<span class="rounded-md bg-[#E5484D]/15 px-2.5 py-0.5 font-mono text-[10px] font-bold tracking-wider text-[#F26D71] uppercase">
								{selectedComic.category || 'manhwa'}
							</span>
							<span class="font-mono text-[11px] text-zinc-500">/{selectedComic.slug}</span>

							<label class="ml-auto inline-flex items-center gap-1.5 rounded-lg border border-white/[0.09] bg-[#0B0B0D] px-2.5 py-1 text-[11px] text-zinc-300">
								<Languages class="h-3.5 w-3.5 text-amber-400" />
								<span class="text-zinc-500">RAW:</span>
								<select
									aria-label="Bahasa RAW buku ini"
									disabled={savingRawLang}
									value={selectedComic.raw_language || 'auto'}
									onchange={(e) => updateBookRawLanguage((e.currentTarget as HTMLSelectElement).value)}
									class="cursor-pointer bg-transparent pr-1 font-semibold text-zinc-100 outline-none disabled:opacity-50"
								>
									<option class="bg-[#131317] text-zinc-100" value="auto">Auto (EN / ZH)</option>
									<option class="bg-[#131317] text-zinc-100" value="en">English (EN)</option>
									<option class="bg-[#131317] text-zinc-100" value="ko">Korea (KR · Hangul)</option>
									<option class="bg-[#131317] text-zinc-100" value="ja">Jepang (JP · Vertikal RTL)</option>
									<option class="bg-[#131317] text-zinc-100" value="zh">Cina (ZH · Hanzi)</option>
								</select>
							</label>
						</div>

						{#if renamingBook}
							<form
								onsubmit={(e) => {
									e.preventDefault();
									saveBookRename();
								}}
								class="mt-3 flex flex-wrap items-center gap-2"
							>
								<input
									bind:value={renameValue}
									class="min-w-[240px] flex-1 rounded-xl border border-[#E5484D]/60 bg-[#0B0B0D] px-3.5 py-2 text-base font-bold text-white outline-none"
								/>
								<button
									type="submit"
									class="inline-flex items-center gap-1 rounded-xl bg-[#E5484D] px-3.5 py-2 text-xs font-semibold text-white hover:bg-[#F2555A]"
								>
									<Check class="h-3.5 w-3.5" />
									Simpan
								</button>
								<button
									type="button"
									onclick={() => (renamingBook = false)}
									class="rounded-xl border border-white/10 px-3 py-2 text-xs text-zinc-400 hover:text-white"
								>
									Batal
								</button>
							</form>
						{:else}
							<h1 class="mt-2.5 text-2xl font-extrabold tracking-tight text-white sm:text-3xl">
								{selectedComic.title}
							</h1>
						{/if}

						<div class="mt-3 flex flex-wrap items-center gap-x-5 gap-y-2 text-xs text-zinc-400">
							<span>
								<strong class="font-mono text-white">{chapters.length}</strong> Chapter
							</span>
							<span>
								<strong class="font-mono text-white">{selectedComic.job_count || 0}</strong> Job Diproses
							</span>
							{#if selectedComic.updated_at}
								<span>Diperbarui {formatRelativeTime(selectedComic.updated_at)}</span>
							{/if}
						</div>
					</div>

					<!-- Action Buttons -->
					<div class="mt-6 flex flex-wrap items-center gap-2.5">
						<button
							type="button"
							onclick={openChapterUploadModal}
							class="inline-flex items-center gap-2 rounded-xl bg-[#E5484D] px-4 py-2.5 text-xs font-semibold text-white shadow-sm transition hover:bg-[#F2555A]"
						>
							<UploadCloud class="h-4 w-4" />
							Kerjakan Chapter Baru
						</button>

						<button
							type="button"
							onclick={() => (bookSubTab = bookSubTab === 'downloader' ? 'chapters' : 'downloader')}
							class="inline-flex items-center gap-2 rounded-xl border px-4 py-2.5 text-xs font-semibold transition {bookSubTab ===
							'downloader'
								? 'border-emerald-500/40 bg-emerald-500/15 text-emerald-200'
								: 'border-white/12 bg-[#1A1A21] text-zinc-100 hover:border-white/20 hover:bg-[#22222B]'}"
						>
							<Download class="h-4 w-4 text-emerald-400" />
							Unduh RAW &amp; Auto-TL
						</button>

						<button
							type="button"
							onclick={() =>
								onOpenMemory({
									title: selectedComic.title,
									slug: selectedComic.slug,
									comicId: selectedComic.id
								})}
							class="inline-flex items-center gap-2 rounded-xl border border-white/12 bg-[#1A1A21] px-4 py-2.5 text-xs font-semibold text-zinc-100 transition hover:border-white/20 hover:bg-[#22222B]"
						>
							<BookMarked class="h-4 w-4 text-[#E5A93C]" />
							Memory &amp; Glossary
						</button>
					</div>
				</div>
			</div>
		</section>

		<!-- Live Active Jobs Strip for This Book -->
		{#if selectedBookActiveJobs.length > 0}
			<section class="rounded-2xl border border-sky-500/25 bg-[#11151B] p-4">
				<div class="flex items-center gap-2 text-xs font-semibold text-sky-300">
					<Loader2 class="h-3.5 w-3.5 animate-spin" />
					<span>Sedang Dikerjakan ({selectedBookActiveJobs.length})</span>
				</div>
				<div class="mt-3 space-y-2.5">
					{#each selectedBookActiveJobs as job (job.id)}
						<div class="flex flex-col gap-2 rounded-xl border border-white/[0.07] bg-[#0D1015] px-4 py-3 sm:flex-row sm:items-center sm:justify-between">
							<div class="min-w-0">
								<div class="flex items-center gap-2">
									<span class="font-mono text-xs font-bold text-white">
										Ch. {job.options?.chapter || '?'}
									</span>
									<StatusBadge status={job.status} />
									<span class="font-mono text-[11px] text-zinc-400">{job.stage || 'Menunggu'}</span>
								</div>
							</div>
							<div class="flex items-center gap-3 sm:w-56">
								<div class="h-1.5 flex-1 overflow-hidden rounded-full bg-white/10">
									<div
										class="h-full rounded-full bg-sky-400 transition-all duration-300"
										style="width: {Math.max(5, Math.round((job.progress || 0) * 100))}%"
									></div>
								</div>
								<span class="w-9 text-right font-mono text-[11px] text-sky-300">
									{Math.round((job.progress || 0) * 100)}%
								</span>
							</div>
						</div>
					{/each}
				</div>
			</section>
		{/if}

		<!-- Book Sub-View Switcher: Daftar Chapter vs Downloader RAW Buku Ini -->
		<div class="flex flex-wrap items-center justify-between gap-3">
			<div class="inline-flex items-center gap-1 rounded-xl border border-white/[0.08] bg-[#131317] p-1">
				<button
					type="button"
					onclick={() => (bookSubTab = 'chapters')}
					class="inline-flex items-center gap-2 rounded-lg px-3.5 py-2 text-xs font-semibold transition {bookSubTab ===
					'chapters'
						? 'bg-[#E5484D] text-white'
						: 'text-zinc-400 hover:text-zinc-100'}"
				>
					<Layers class="h-3.5 w-3.5" />
					Daftar Chapter
					<span class="rounded bg-white/15 px-1.5 py-0.5 font-mono text-[10px]">
						{chapters.length}
					</span>
				</button>
				<button
					type="button"
					onclick={() => (bookSubTab = 'downloader')}
					class="inline-flex items-center gap-2 rounded-lg px-3.5 py-2 text-xs font-semibold transition {bookSubTab ===
					'downloader'
						? 'bg-[#E5484D] text-white'
						: 'text-zinc-400 hover:text-zinc-100'}"
				>
					<Download class="h-3.5 w-3.5" />
					Unduh RAW Buku Ini
				</button>
			</div>

			{#if bookSubTab === 'chapters'}
				<div class="flex items-center gap-2">
					<button
						type="button"
						onclick={() => (chapterSortDesc = !chapterSortDesc)}
						class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-3 py-1.5 text-[11px] font-semibold text-zinc-300 hover:bg-[#1B1B22]"
					>
						<ArrowUpDown class="h-3 w-3 text-zinc-400" />
						{chapterSortDesc ? 'Terbaru' : 'Terlama'}
					</button>

					{#if !showEmptyChapterForm}
						<button
							type="button"
							onclick={() => {
								emptyChapterNum = suggestNextChapter();
								showEmptyChapterForm = true;
							}}
							class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-3 py-1.5 text-[11px] font-semibold text-zinc-400 hover:bg-[#1B1B22] hover:text-zinc-200"
						>
							<FolderPlus class="h-3 w-3" />
							Slot Kosong
						</button>
					{/if}
				</div>
			{/if}
		</div>

		{#if bookSubTab === 'downloader'}
			<BookDownloaderPanel
				comic={selectedComic}
				bookChapters={chapters}
				onEnqueued={async () => {
					await onRefresh();
					if (selectedComic) {
						await loadChapters(selectedComic.id, true);
					}
				}}
				{onNotify}
			/>
		{:else}
		<!-- Chapter List Section -->
		<section class="space-y-3">

			{#if showEmptyChapterForm}
				<form
					onsubmit={(e) => {
						e.preventDefault();
						createEmptyChapter();
					}}
					class="flex flex-wrap items-center gap-2 rounded-xl border border-white/10 bg-[#131317] p-3"
				>
					<span class="text-xs text-zinc-400">Nomor Chapter:</span>
					<input
						bind:value={emptyChapterNum}
						placeholder="mis. 18"
						class="w-32 rounded-lg border border-white/10 bg-[#0B0B0D] px-3 py-1.5 font-mono text-xs text-white outline-none focus:border-[#E5484D]"
					/>
					<button
						type="submit"
						class="rounded-lg bg-[#E5484D] px-3 py-1.5 text-xs font-semibold text-white hover:bg-[#F2555A]"
					>
						Simpan Slot
					</button>
					<button
						type="button"
						onclick={() => (showEmptyChapterForm = false)}
						class="rounded-lg px-2.5 py-1.5 text-xs text-zinc-400 hover:text-white"
					>
						Batal
					</button>
				</form>
			{/if}

			{#if loadingChapters}
				<div class="flex items-center justify-center rounded-2xl border border-white/[0.07] bg-[#131317] py-16 text-xs text-zinc-400">
					<Loader2 class="mr-2 h-4 w-4 animate-spin text-[#E5484D]" />
					Memuat daftar chapter...
				</div>
			{:else if displayedChapters.length === 0}
				<div class="flex flex-col items-center justify-center rounded-2xl border border-dashed border-white/12 bg-[#131317]/60 px-6 py-16 text-center">
					<Layers class="h-7 w-7 text-zinc-600" />
					<h3 class="mt-3 text-sm font-bold text-white">Belum Ada Chapter</h3>
					<p class="mt-1 max-w-sm text-xs text-zinc-400">
						Unggah raw PNG/JPG/ZIP untuk langsung menerjemahkan chapter pertama dari <strong class="text-zinc-200">{selectedComic.title}</strong>.
					</p>
					<div class="mt-4 flex flex-wrap items-center justify-center gap-2.5">
						<button
							type="button"
							onclick={() => (bookSubTab = 'downloader')}
							class="inline-flex items-center gap-2 rounded-xl bg-[#E5484D] px-4 py-2 text-xs font-semibold text-white hover:bg-[#F2555A]"
						>
							<Download class="h-3.5 w-3.5" />
							Unduh RAW &amp; Auto-TL
						</button>
						<button
							type="button"
							onclick={openChapterUploadModal}
							class="inline-flex items-center gap-2 rounded-xl border border-white/12 bg-[#1A1A21] px-4 py-2 text-xs font-semibold text-zinc-100 hover:bg-[#23232D]"
						>
							<UploadCloud class="h-3.5 w-3.5" />
							Unggah Manual
						</button>
					</div>
				</div>
			{:else}
				<div class="overflow-hidden rounded-2xl border border-white/[0.08] bg-[#131317] divide-y divide-white/[0.06]">
					{#each displayedChapters as ch (ch.id)}
						{@const pages = ch.page_count ?? 0}
						{@const hasPages = pages > 0}
						{@const isRealRow = !ch.id.startsWith('virtual:')}
						<div class="flex flex-col gap-3 px-4 py-3.5 transition hover:bg-white/[0.025] sm:flex-row sm:items-center sm:justify-between sm:px-5">
							<!-- Chapter Identity -->
							<div class="flex min-w-0 items-center gap-3.5">
								<div class="flex h-10 min-w-[3.25rem] shrink-0 items-center justify-center rounded-xl border border-white/[0.08] bg-[#1A1A22] px-2.5 font-mono text-xs font-bold text-white">
									Ch.{ch.number}
								</div>
								<div class="min-w-0">
									<div class="flex flex-wrap items-center gap-2">
										<span class="text-sm font-semibold text-white">
											Chapter {ch.number}
										</span>
										{#if ch.latest_status && ch.latest_status !== 'EMPTY'}
											<StatusBadge status={ch.latest_status} />
										{:else if !hasPages}
											<span class="rounded-md bg-white/[0.06] px-2 py-0.5 font-mono text-[10px] text-zinc-400">
												BELUM ADA HASIL
											</span>
										{/if}
									</div>
									<div class="mt-0.5 flex flex-wrap items-center gap-x-3 text-[11px] text-zinc-500">
										<span>{pages} halaman</span>
										<span>&middot;</span>
										<span>{ch.job_count || 0} job</span>
										{#if ch.updated_at}
											<span>&middot;</span>
											<span>{formatRelativeTime(ch.updated_at)}</span>
										{/if}
									</div>
								</div>
							</div>

							<!-- Chapter Actions -->
							<div class="flex flex-wrap items-center gap-2">
								{#if hasPages}
									<button
										type="button"
										onclick={() =>
											onOpenMergedReader({
												title: selectedComic.title,
												titleSlug: selectedComic.slug,
												chapter: ch.number
											})}
										class="inline-flex items-center gap-1.5 rounded-xl bg-[#E5484D] px-3.5 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A]"
									>
										<Maximize2 class="h-3.5 w-3.5" />
										Baca Webtoon
									</button>
								{/if}

								{#if ch.latest_job_id}
									<button
										type="button"
										onclick={() => onOpenEditor(ch.latest_job_id!)}
										class="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-[#1B1B22] px-3 py-2 text-xs font-medium text-zinc-200 transition hover:border-white/20 hover:text-white"
									>
										<PenSquare class="h-3.5 w-3.5 text-zinc-400" />
										Editor
									</button>
								{/if}

								{#if hasPages}
									<a
										href={`/api/chapters/merged/download?title_slug=${encodeURIComponent(selectedComic.slug)}&chapter=${encodeURIComponent(ch.number)}`}
										class="inline-flex items-center gap-1.5 rounded-xl border border-white/10 bg-[#1B1B22] px-3 py-2 text-xs font-medium text-zinc-300 transition hover:border-white/20 hover:text-white"
										title="Download ZIP seluruh halaman chapter (WebP)"
									>
										<Download class="h-3.5 w-3.5 text-zinc-400" />
										ZIP
									</a>
								{/if}

								{#if !hasPages}
									<button
										type="button"
										onclick={() => {
											uploadChapter = ch.number;
											uploadFiles = [];
											showUploadModal = true;
										}}
										class="inline-flex items-center gap-1.5 rounded-xl border border-[#E5484D]/40 bg-[#E5484D]/12 px-3 py-2 text-xs font-semibold text-[#FF8A8E] transition hover:bg-[#E5484D]/20"
									>
										<UploadCloud class="h-3.5 w-3.5" />
										Unggah Raw
									</button>
								{/if}

								{#if isRealRow}
									{#if confirmDeleteChapterId === ch.id}
										<div class="flex items-center gap-1 rounded-xl border border-[#E5484D]/40 bg-[#1F1215] px-2 py-1">
											<button
												type="button"
												onclick={() => deleteChapter(ch)}
												class="rounded-lg bg-[#E5484D] px-2 py-1 text-[11px] font-semibold text-white"
											>
												Hapus
											</button>
											<button
												type="button"
												onclick={() => (confirmDeleteChapterId = null)}
												class="px-1.5 text-[11px] text-zinc-400 hover:text-white"
											>
												Batal
											</button>
										</div>
									{:else}
										<button
											type="button"
											onclick={() => (confirmDeleteChapterId = ch.id)}
											class="rounded-xl border border-white/[0.07] p-2 text-zinc-500 transition hover:border-[#E5484D]/40 hover:text-[#E5484D]"
											title="Hapus slot chapter"
										>
											<Trash2 class="h-3.5 w-3.5" />
										</button>
									{/if}
								{/if}
							</div>
						</div>
					{/each}
				</div>
			{/if}
		</section>
		{/if}
	</div>

	<!-- ======================================================================= -->
	<!-- MODAL: KERJAKAN CHAPTER BARU (PRE-LOCKED TO OPENED BOOK)                -->
	<!-- ======================================================================= -->
	{#if showUploadModal}
		<div
			class="fixed inset-0 z-50 flex items-center justify-center bg-black/78 p-4 backdrop-blur-sm"
			role="dialog"
			aria-modal="true"
		>
			<div class="w-full max-w-lg rounded-2xl border border-white/10 bg-[#131317] p-6 shadow-2xl">
				<div class="flex items-start justify-between gap-3">
					<div>
						<p class="font-mono text-[10px] font-semibold tracking-wider text-[#E5484D] uppercase">
							{selectedComic.title}
						</p>
						<h3 class="mt-0.5 text-base font-bold text-white">Kerjakan Chapter Baru</h3>
					</div>
					<button
						type="button"
						onclick={() => (showUploadModal = false)}
						class="rounded-lg p-1 text-zinc-500 hover:bg-white/5 hover:text-white"
					>
						<X class="h-4 w-4" />
					</button>
				</div>

				<div class="mt-5 space-y-4">
					<!-- Chapter Number & Pipeline Mode -->
					<div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
						<div>
							<label class="mb-1.5 block text-xs font-medium text-zinc-300" for="book-ch-num">
								Nomor Chapter
							</label>
							<input
								id="book-ch-num"
								bind:value={uploadChapter}
								placeholder="mis. 18"
								class="w-full rounded-xl border border-white/10 bg-[#0B0B0D] px-3.5 py-2 font-mono text-sm font-semibold text-white outline-none focus:border-[#E5484D]"
							/>
						</div>

						<div>
							<span class="mb-1.5 block text-xs font-medium text-zinc-300">Mode Pipeline</span>
							<div class="grid grid-cols-2 gap-1.5 rounded-xl border border-white/10 bg-[#0B0B0D] p-1">
								<button
									type="button"
									onclick={() => (uploadMode = 'translate')}
									class="rounded-lg py-1.5 text-xs font-semibold transition {uploadMode === 'translate'
										? 'bg-[#E5484D] text-white'
										: 'text-zinc-400 hover:text-white'}"
								>
									Terjemahkan
								</button>
								<button
									type="button"
									onclick={() => (uploadMode = 'clean_only')}
									class="rounded-lg py-1.5 text-xs font-semibold transition {uploadMode === 'clean_only'
										? 'bg-[#E5484D] text-white'
										: 'text-zinc-400 hover:text-white'}"
								>
									Clean Only
								</button>
							</div>
						</div>
					</div>

					<!-- Raw Strip Mode -->
					<div class="flex items-center justify-between rounded-xl border border-white/[0.07] bg-[#0B0B0D] px-3.5 py-2.5 text-xs">
						<div>
							<div class="font-medium text-zinc-200">Mode Input Strip</div>
							<div class="text-[11px] text-zinc-500">
								{uploadRawMode === 'joined' ? 'Gabungkan potongan pendek secara lossless' : 'Pertahankan strip asli sesuai file'}
							</div>
						</div>
						<select
							bind:value={uploadRawMode}
							class="rounded-lg border border-white/10 bg-[#15151B] px-2.5 py-1.5 text-xs font-medium text-zinc-200 outline-none"
						>
							<option value="original">Asli</option>
							<option value="joined">Gabung Strip</option>
						</select>
					</div>

					<!-- Dropzone -->
					<div
						role="button"
						tabindex="0"
						ondragover={(e) => {
							e.preventDefault();
							uploadDragging = true;
						}}
						ondragleave={() => (uploadDragging = false)}
						ondrop={(e) => {
							e.preventDefault();
							uploadDragging = false;
							addUploadFiles(e.dataTransfer?.files ?? null);
						}}
						onclick={() => uploadFileInput?.click()}
						onkeydown={(e) => e.key === 'Enter' && uploadFileInput?.click()}
						class="flex cursor-pointer flex-col items-center justify-center rounded-2xl border border-dashed px-5 py-7 text-center transition {uploadDragging
							? 'border-[#E5484D] bg-[#E5484D]/10'
							: 'border-white/14 bg-[#0B0B0D] hover:border-white/25'}"
					>
						<UploadCloud class="h-7 w-7 text-[#E5484D]" />
						<p class="mt-2 text-xs font-semibold text-zinc-200">
							Tarik &amp; lepas halaman raw di sini, atau klik untuk memilih
						</p>
						<p class="mt-1 text-[11px] text-zinc-500">Mendukung banyak PNG / JPG / WebP atau 1 arsip ZIP</p>
						<input
							bind:this={uploadFileInput}
							type="file"
							multiple
							accept=".png,.jpg,.jpeg,.webp,.zip,image/*"
							onchange={(e) => addUploadFiles((e.currentTarget as HTMLInputElement).files)}
							class="hidden"
						/>
					</div>

					{#if uploadFiles.length > 0}
						<div class="max-h-36 space-y-1.5 overflow-y-auto rounded-xl border border-white/[0.07] bg-[#0B0B0D] p-2.5">
							<div class="flex items-center justify-between px-1 text-[11px] text-zinc-400">
								<span>{uploadFiles.length} file dipilih</span>
								<button
									type="button"
									onclick={() => (uploadFiles = [])}
									class="text-[#E5484D] hover:underline"
								>
									Kosongkan
								</button>
							</div>
							{#each uploadFiles as f, idx}
								<div class="flex items-center justify-between gap-2 rounded-lg bg-[#14141A] px-2.5 py-1.5 text-xs">
									<div class="flex min-w-0 items-center gap-2">
										<FileImage class="h-3.5 w-3.5 shrink-0 text-zinc-400" />
										<span class="truncate text-zinc-200">{f.name}</span>
									</div>
									<button
										type="button"
										onclick={() => removeUploadFile(idx)}
										class="text-zinc-500 hover:text-white"
									>
										<X class="h-3.5 w-3.5" />
									</button>
								</div>
							{/each}
						</div>
					{/if}
				</div>

				<div class="mt-6 flex justify-end gap-2">
					<button
						type="button"
						onclick={() => (showUploadModal = false)}
						class="rounded-xl border border-white/10 px-4 py-2 text-xs font-medium text-zinc-300 hover:bg-white/5"
					>
						Batal
					</button>
					<button
						type="button"
						disabled={uploading || uploadFiles.length === 0}
						onclick={submitChapterJob}
						class="inline-flex items-center gap-2 rounded-xl bg-[#E5484D] px-4 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A] disabled:opacity-45"
					>
						{#if uploading}
							<Loader2 class="h-3.5 w-3.5 animate-spin" />
							Mengunggah...
						{:else}
							<Play class="h-3.5 w-3.5" />
							Mulai Kerjakan
						{/if}
					</button>
				</div>
			</div>
		</div>
	{/if}
{/if}
