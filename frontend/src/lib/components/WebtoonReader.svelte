<script lang="ts">
	import {
		ArrowLeft,
		ArrowUp,
		ChevronDown,
		ChevronUp,
		Crop,
		Download,
		Eye,
		EyeOff,
		Layers,
		Loader2,
		Maximize2,
		Minimize2,
		Minus,
		PenSquare,
		Plus,
		X
	} from 'lucide-svelte';
	import { onDestroy, onMount, tick } from 'svelte';
	import { apiFetch, type Job, type PageImage } from '$lib/api';

	let {
		job = null,
		mergedChapter = null,
		initialPageIndex = 0,
		onClose,
		onEditPage
	}: {
		job?: Job | null;
		mergedChapter?: { title: string; titleSlug: string; chapter: string } | null;
		initialPageIndex?: number;
		onClose: () => void;
		onEditPage?: (jobId: string, pageId: string) => void;
	} = $props();

	let pages = $state<PageImage[]>([]);
	let loading = $state(true);
	let errorMsg = $state('');
	let mergedJobCount = $state(1);

	let showHud = $state(true);
	let showOriginal = $state(false);
	let applyCrop = $state(false);
	let isFullscreen = $state(false);
	let widthMode = $state<'640' | '800' | '960' | 'full'>('800');
	let scrollProgress = $state(0);
	let activePageIdx = $state(0);
	let cacheBust = $state(Date.now());

	let scrollEl: HTMLDivElement | null = $state(null);
	let pageEls = $state<Array<HTMLElement | null>>([]);

	const widthOrder: Array<'640' | '800' | '960' | 'full'> = ['640', '800', '960', 'full'];
	const widthLabels: Record<'640' | '800' | '960' | 'full', string> = {
		'640': '640px',
		'800': '800px',
		'960': '960px',
		full: '100%'
	};

	let containerMaxWidth = $derived(
		widthMode === 'full' ? '100%' : `${widthMode}px`
	);
	let comicTitle = $derived(
		mergedChapter?.title || job?.options?.comic_title || job?.options?.title || 'Tanpa Judul'
	);
	let chapterLabel = $derived(
		mergedChapter?.chapter || job?.options?.chapter || job?.options?.chapter_number || '1'
	);
	let downloadUrl = $derived(
		mergedChapter
			? `/api/chapters/merged/download?title_slug=${encodeURIComponent(mergedChapter.titleSlug)}&chapter=${encodeURIComponent(mergedChapter.chapter)}`
			: job
				? `/api/jobs/${job.id}/download`
				: '#'
	);

	function stepWidth(delta: number) {
		const idx = widthOrder.indexOf(widthMode);
		const next = Math.min(widthOrder.length - 1, Math.max(0, idx + delta));
		widthMode = widthOrder[next];
	}

	function pageSrc(p: PageImage): string {
		const kind = showOriginal ? '&kind=original' : '';
		const crop = applyCrop ? '&crop=1' : '';
		return `/api/images/${p.id}/preview?w=1080${crop}${kind}&t=${cacheBust}`;
	}

	function handleScroll() {
		if (!scrollEl) return;
		const maxScroll = Math.max(1, scrollEl.scrollHeight - scrollEl.clientHeight);
		scrollProgress = Math.min(100, Math.max(0, (scrollEl.scrollTop / maxScroll) * 100));

		// Determine which page crosses the upper third of the viewport
		const probeY = scrollEl.scrollTop + scrollEl.clientHeight * 0.3;
		let found = 0;
		for (let i = 0; i < pageEls.length; i++) {
			const el = pageEls[i];
			if (!el) continue;
			if (el.offsetTop <= probeY) {
				found = i;
			} else {
				break;
			}
		}
		activePageIdx = found;
	}

	function jumpToPage(index: number, behavior: ScrollBehavior = 'smooth') {
		const clamped = Math.max(0, Math.min(pages.length - 1, index));
		activePageIdx = clamped;
		const el = pageEls[clamped];
		if (el && scrollEl) {
			scrollEl.scrollTo({ top: el.offsetTop, behavior });
		}
	}

	function scrollToTop() {
		scrollEl?.scrollTo({ top: 0, behavior: 'smooth' });
	}

	async function toggleBrowserFullscreen() {
		try {
			if (!document.fullscreenElement) {
				await document.documentElement.requestFullscreen();
				isFullscreen = true;
			} else {
				await document.exitFullscreen();
				isFullscreen = false;
			}
		} catch {
			// Fullscreen API may be restricted in some embedded contexts
		}
	}

	function onFullscreenChange() {
		isFullscreen = Boolean(document.fullscreenElement);
	}

	function onKeyDown(e: KeyboardEvent) {
		if (e.key === 'Escape') {
			if (document.fullscreenElement) {
				document.exitFullscreen().catch(() => {});
			} else {
				onClose();
			}
		} else if (e.key === 'h' || e.key === 'H') {
			showHud = !showHud;
		} else if (e.key === 'r' || e.key === 'R') {
			showOriginal = !showOriginal;
		} else if (e.key === 'f' || e.key === 'F') {
			toggleBrowserFullscreen();
		} else if (e.key === 'ArrowRight' || e.key === 'PageDown') {
			if (scrollEl && e.key === 'ArrowRight') {
				jumpToPage(activePageIdx + 1);
			}
		} else if (e.key === 'ArrowLeft') {
			jumpToPage(activePageIdx - 1);
		}
	}

	onMount(async () => {
		document.body.style.overflow = 'hidden';
		window.addEventListener('keydown', onKeyDown);
		document.addEventListener('fullscreenchange', onFullscreenChange);

		try {
			loading = true;
			if (mergedChapter) {
				const res = await apiFetch<{ images: PageImage[]; job_ids: string[] }>(
					`/chapters/merged/images?title_slug=${encodeURIComponent(mergedChapter.titleSlug)}&chapter=${encodeURIComponent(mergedChapter.chapter)}`
				);
				pages = res.images ?? [];
				mergedJobCount = res.job_ids?.length ?? 1;
			} else if (job) {
				pages = await apiFetch<PageImage[]>(`/jobs/${job.id}/images`);
				mergedJobCount = 1;
			}
			pageEls = new Array(pages.length).fill(null);
			await tick();
			if (initialPageIndex > 0 && initialPageIndex < pages.length) {
				jumpToPage(initialPageIndex, 'instant');
			}
		} catch (err) {
			errorMsg = err instanceof Error ? err.message : 'Gagal memuat halaman chapter.';
		} finally {
			loading = false;
		}
	});

	onDestroy(() => {
		document.body.style.overflow = '';
		window.removeEventListener('keydown', onKeyDown);
		document.removeEventListener('fullscreenchange', onFullscreenChange);
		if (document.fullscreenElement) {
			document.exitFullscreen().catch(() => {});
		}
	});
</script>

<div class="fixed inset-0 z-50 flex flex-col bg-[#050508] text-zinc-100">
	<!-- Ultra-thin Top Scroll Progress Indicator -->
	<div class="pointer-events-none fixed top-0 right-0 left-0 z-[60] h-[2px] bg-[#131317]">
		<div
			class="h-full bg-[#E5484D] transition-[width] duration-75"
			style="width: {scrollProgress}%"
		></div>
	</div>

	<!-- Auto-Hide Floating Top HUD -->
	<header
		class="fixed top-0 right-0 left-0 z-50 flex flex-wrap items-center justify-between gap-2 border-b border-white/[0.08] bg-[#0B0B0D]/90 px-4 py-2.5 backdrop-blur-md transition-all duration-200 {showHud
			? 'translate-y-0 opacity-100'
			: 'pointer-events-none -translate-y-full opacity-0'}"
	>
		<div class="flex min-w-0 items-center gap-3">
			<button
				type="button"
				onclick={onClose}
				class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-white/[0.12] hover:bg-zinc-800 hover:text-white"
				title="Tutup Reader (Esc)"
			>
				<ArrowLeft class="h-3.5 w-3.5" />
				<span class="hidden sm:inline">Kembali</span>
			</button>

			<div class="min-w-0">
				<div class="flex items-center gap-2">
					<h2 class="truncate text-xs font-semibold text-white sm:text-sm">{comicTitle}</h2>
					<span class="shrink-0 rounded bg-[#E5484D]/18 px-1.5 py-0.5 font-mono text-[10px] font-medium text-[#FF8A8E]">
						Ch. {chapterLabel}
					</span>
				</div>
				{#if pages.length > 0}
					<p class="font-mono text-[11px] text-zinc-400">
						Halaman {activePageIdx + 1} / {pages.length} · {Math.round(scrollProgress)}% · {showOriginal ? 'RAW ASLI' : 'TERJEMAHAN'}
					</p>
				{/if}
			</div>
		</div>

		<div class="flex flex-wrap items-center gap-1.5">
			<!-- Translated vs Raw Original Toggle -->
			<button
				type="button"
				onclick={() => (showOriginal = !showOriginal)}
				class="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition {showOriginal
					? 'border-amber-500/50 bg-amber-500/15 text-amber-300'
					: 'border-white/[0.08] bg-[#131317] text-zinc-300 hover:border-white/[0.12] hover:text-white'}"
				title="Bandingkan Raw vs Terjemahan (R)"
			>
				<Layers class="h-3.5 w-3.5" />
				<span>{showOriginal ? 'Raw Asli' : 'Terjemahan'}</span>
			</button>

			<!-- Crop Toggle -->
			<button
				type="button"
				onclick={() => (applyCrop = !applyCrop)}
				class="hidden items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition sm:inline-flex {applyCrop
					? 'border-[#E5484D]/50 bg-[#E5484D]/14 text-[#FF8A8E]'
					: 'border-white/[0.08] bg-[#131317] text-zinc-300 hover:border-white/[0.12] hover:text-white'}"
				title="Terapkan crop vertikal"
			>
				<Crop class="h-3.5 w-3.5" />
				<span>Crop</span>
			</button>

			<!-- Reading Width Control -->
			<div class="hidden items-center rounded-lg border border-white/[0.08] bg-[#131317] p-0.5 text-xs md:inline-flex">
				<button
					type="button"
					onclick={() => stepWidth(-1)}
					disabled={widthMode === '640'}
					class="rounded p-1 text-zinc-400 hover:text-white disabled:opacity-35"
					title="Perkecil lebar strip"
				>
					<Minus class="h-3.5 w-3.5" />
				</button>
				<span class="w-12 text-center font-mono text-[11px] text-zinc-300">{widthLabels[widthMode]}</span>
				<button
					type="button"
					onclick={() => stepWidth(1)}
					disabled={widthMode === 'full'}
					class="rounded p-1 text-zinc-400 hover:text-white disabled:opacity-35"
					title="Perlebar strip"
				>
					<Plus class="h-3.5 w-3.5" />
				</button>
			</div>

			{#if onEditPage && pages[activePageIdx]}
				<button
					type="button"
					onclick={() => onEditPage?.(pages[activePageIdx].job_id || job?.id || '', pages[activePageIdx].id)}
					class="hidden items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-[#E5484D]/50 hover:text-white sm:inline-flex"
					title="Edit bubble di halaman ini"
				>
					<PenSquare class="h-3.5 w-3.5 text-[#E5484D]" />
					<span>Edit Hal {activePageIdx + 1}</span>
				</button>
			{/if}

			<a
				href={downloadUrl}
				class="hidden items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-white/[0.12] hover:text-white lg:inline-flex"
				title="Download Chapter ZIP"
			>
				<Download class="h-3.5 w-3.5" />
				<span>{mergedChapter ? 'Full ZIP' : 'ZIP'}</span>
			</a>

			<button
				type="button"
				onclick={toggleBrowserFullscreen}
				class="rounded-lg border border-white/[0.08] bg-[#131317] p-1.5 text-zinc-300 transition hover:border-white/[0.12] hover:text-white"
				title="Fullscreen Layar Penuh (F)"
			>
				{#if isFullscreen}
					<Minimize2 class="h-3.5 w-3.5" />
				{:else}
					<Maximize2 class="h-3.5 w-3.5" />
				{/if}
			</button>

			<button
				type="button"
				onclick={onClose}
				class="rounded-lg border border-white/[0.08] bg-[#131317] p-1.5 text-zinc-400 transition hover:border-rose-500/40 hover:bg-rose-500/15 hover:text-rose-300"
				title="Tutup (Esc)"
			>
				<X class="h-3.5 w-3.5" />
			</button>
		</div>
	</header>

	<!-- Continuous Vertical Webtoon Scroll Stage -->
	<div
		bind:this={scrollEl}
		onscroll={handleScroll}
		class="flex-1 overflow-y-auto scroll-smooth"
	>
		{#if loading}
			<div class="flex h-full flex-col items-center justify-center gap-3 text-zinc-400">
				<Loader2 class="h-7 w-7 animate-spin text-[#E5484D]" />
				<p class="text-xs font-medium">Memuat strip chapter...</p>
			</div>
		{:else if errorMsg}
			<div class="flex h-full flex-col items-center justify-center gap-3 p-6 text-center">
				<p class="text-sm font-medium text-rose-300">{errorMsg}</p>
				<button
					type="button"
					onclick={onClose}
					class="rounded-lg bg-zinc-800 px-4 py-2 text-xs font-medium text-white hover:bg-zinc-700"
				>
					Tutup Reader
				</button>
			</div>
		{:else if pages.length === 0}
			<div class="flex h-full flex-col items-center justify-center gap-3 p-6 text-center text-zinc-400">
				<p class="text-sm">Belum ada halaman yang selesai di-render pada job ini.</p>
				<button
					type="button"
					onclick={onClose}
					class="rounded-lg bg-zinc-800 px-4 py-2 text-xs font-medium text-white hover:bg-zinc-700"
				>
					Kembali
				</button>
			</div>
		{:else}
			<!-- Click/tap comic strip to toggle HUD like Webtoon app -->
			<!-- svelte-ignore a11y_click_events_have_key_events -->
			<!-- svelte-ignore a11y_no_static_element_interactions -->
			<div
				onclick={() => (showHud = !showHud)}
				class="mx-auto w-full cursor-pointer pt-14 pb-28 transition-[max-width] duration-200"
				style="max-width: {containerMaxWidth};"
			>
				<div class="flex flex-col gap-0 leading-none shadow-2xl shadow-black">
					{#each pages as p, idx (p.id)}
						<section
							bind:this={pageEls[idx]}
							class="relative w-full bg-[#0B0B0D]"
							data-page-index={idx}
						>
							<img
								src={pageSrc(p)}
								alt="{comicTitle} Ch.{chapterLabel} — Halaman {idx + 1}"
								loading={idx <= 1 ? 'eager' : 'lazy'}
								decoding="async"
								class="block h-auto w-full select-none"
							/>
						</section>
					{/each}
				</div>

				<!-- End of Chapter Footer -->
				<div
					onclick={(e) => e.stopPropagation()}
					class="mt-10 rounded-2xl border border-white/[0.08] bg-[#131317]/75 p-6 text-center backdrop-blur-sm"
				>
					<p class="font-mono text-[11px] tracking-widest text-[#E5484D] uppercase">Akhir Chapter</p>
					<h3 class="mt-1 text-base font-semibold text-white">
						{comicTitle} — Chapter {chapterLabel}
					</h3>
					<p class="mt-1 text-xs text-zinc-400">
						{pages.length} halaman selesai dibaca · Mode {showOriginal ? 'Raw Asli' : 'Terjemahan'}
					</p>
					<div class="mt-5 flex flex-wrap items-center justify-center gap-2.5">
						<button
							type="button"
							onclick={scrollToTop}
							class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.12] bg-zinc-800 px-3.5 py-2 text-xs font-medium text-zinc-100 hover:bg-zinc-700"
						>
							<ArrowUp class="h-3.5 w-3.5" />
							Kembali ke Atas
						</button>
						{#if onEditPage && pages[0]}
							<button
								type="button"
								onclick={() => {
									const pg = pages[activePageIdx] ?? pages[0];
									onEditPage?.(pg.job_id || job?.id || '', pg.id);
								}}
								class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-3.5 py-2 text-xs font-semibold text-white hover:bg-[#F2555A]"
							>
								<PenSquare class="h-3.5 w-3.5" />
								Buka di Editor Bubble
							</button>
						{/if}
						<button
							type="button"
							onclick={onClose}
							class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3.5 py-2 text-xs font-medium text-zinc-300 hover:text-white"
						>
							<X class="h-3.5 w-3.5" />
							Tutup Reader
						</button>
					</div>
				</div>
			</div>
		{/if}
	</div>

	<!-- Floating Bottom Navigation Pill -->
	{#if pages.length > 0}
		<div
			class="fixed right-0 bottom-5 left-0 z-50 flex justify-center px-4 transition-all duration-200 {showHud
				? 'translate-y-0 opacity-100'
				: 'pointer-events-none translate-y-12 opacity-0'}"
		>
			<div class="flex items-center gap-2.5 rounded-full border border-white/[0.08] bg-[#0B0B0D]/92 px-3.5 py-2 shadow-2xl backdrop-blur-md">
				<button
					type="button"
					disabled={activePageIdx <= 0}
					onclick={() => jumpToPage(activePageIdx - 1)}
					class="rounded-full p-1 text-zinc-300 transition hover:bg-zinc-800 hover:text-white disabled:opacity-30"
					title="Halaman Sebelumnya"
				>
					<ChevronUp class="h-4 w-4" />
				</button>

				<span class="min-w-[56px] text-center font-mono text-[11px] font-medium text-zinc-200">
					{activePageIdx + 1} / {pages.length}
				</span>

				<input
					type="range"
					min="0"
					max={Math.max(0, pages.length - 1)}
					value={activePageIdx}
					oninput={(e) => jumpToPage(Number((e.target as HTMLInputElement).value))}
					class="h-1 w-28 cursor-pointer accent-[#E5484D] sm:w-44"
					aria-label="Lompat halaman"
				/>

				<button
					type="button"
					disabled={activePageIdx >= pages.length - 1}
					onclick={() => jumpToPage(activePageIdx + 1)}
					class="rounded-full p-1 text-zinc-300 transition hover:bg-zinc-800 hover:text-white disabled:opacity-30"
					title="Halaman Berikutnya"
				>
					<ChevronDown class="h-4 w-4" />
				</button>

				<div class="h-4 w-px bg-zinc-800"></div>

				<button
					type="button"
					onclick={scrollToTop}
					class="rounded-full p-1 text-zinc-400 transition hover:bg-zinc-800 hover:text-white"
					title="Ke Paling Atas"
				>
					<ArrowUp class="h-3.5 w-3.5" />
				</button>

				<button
					type="button"
					onclick={() => (showHud = false)}
					class="rounded-full p-1 text-zinc-400 transition hover:bg-zinc-800 hover:text-white"
					title="Sembunyikan HUD (H)"
				>
					<EyeOff class="h-3.5 w-3.5" />
				</button>
			</div>
		</div>

		<!-- Subtle corner HUD reveal button when HUD is hidden -->
		{#if !showHud}
			<button
				type="button"
				onclick={() => (showHud = true)}
				class="fixed right-4 bottom-4 z-50 inline-flex items-center gap-1.5 rounded-full border border-white/[0.08] bg-[#0B0B0D]/80 px-3 py-1.5 font-mono text-[11px] text-zinc-300 backdrop-blur-md transition hover:border-[#E5484D]/50 hover:text-white"
				title="Tampilkan Kontrol (H)"
			>
				<Eye class="h-3.5 w-3.5 text-[#E5484D]" />
				<span>{activePageIdx + 1}/{pages.length}</span>
			</button>
		{/if}
	{/if}
</div>
