<script lang="ts">
	import {
		AlertTriangle,
		AlignCenter,
		AlignLeft,
		AlignRight,
		ArrowLeft,
		ArrowUp,
		Check,
		ChevronDown,
		ChevronUp,
		Crop,
		Download,
		Eye,
		EyeOff,
		Layers,
		Loader2,
		Maximize2,
		MessageSquareText,
		Minimize2,
		Minus,
		PenSquare,
		Plus,
		Trash2,
		X
	} from 'lucide-svelte';
	import { onDestroy, onMount, tick, untrack } from 'svelte';
	import { apiFetch, type Job, type PageImage, type Region } from '$lib/api';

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
	let peekingRaw = $state(false);
	let applyCrop = $state(false);
	let isFullscreen = $state(false);
	let widthMode = $state<'640' | '800' | '960' | 'full'>('800');
	let scrollProgress = $state(0);
	let activePageIdx = $state(0);
	let cacheBust = $state(Date.now());
	let pageCacheBust = $state<Record<string, number>>({});
	let imgNaturalDims = $state<Record<string, { w: number; h: number }>>({});

	// Inline Quick-Edit & Auto-QC Highlighter state
	let inlineEditMode = $state(false);
	let regionsByPage = $state<Record<string, Region[]>>({});
	let loadingRegionPageIds = $state<Record<string, boolean>>({});
	let editingTarget = $state<{ pageId: string; pageIdx: number; region: Region } | null>(null);
	let formTl = $state('');
	let formFs = $state(18);
	let formAlign = $state<'left' | 'center' | 'right'>('center');
	let formStyle = $state<'roman' | 'italic' | 'bold_italic'>('roman');
	let savingInline = $state(false);
	let deletingInline = $state(false);
	let confirmDeleteInline = $state(false);
	let inlineFeedback = $state<{ msg: string; kind: 'ok' | 'err' } | null>(null);

	let scrollEl: HTMLDivElement | null = $state(null);
	let pageEls = $state<Array<HTMLElement | null>>([]);

	const widthOrder: Array<'640' | '800' | '960' | 'full'> = ['640', '800', '960', 'full'];
	const widthLabels: Record<'640' | '800' | '960' | 'full', string> = {
		'640': '640px',
		'800': '800px',
		'960': '960px',
		full: '100%'
	};

	let showingRawNow = $derived(showOriginal || peekingRaw);
	let containerMaxWidth = $derived(widthMode === 'full' ? '100%' : `${widthMode}px`);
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

	function flashFeedback(msg: string, kind: 'ok' | 'err' = 'ok') {
		inlineFeedback = { msg, kind };
		setTimeout(() => {
			if (inlineFeedback?.msg === msg) inlineFeedback = null;
		}, 2800);
	}

	function stepWidth(delta: number) {
		const idx = widthOrder.indexOf(widthMode);
		const next = Math.min(widthOrder.length - 1, Math.max(0, idx + delta));
		widthMode = widthOrder[next];
	}

	function pageSrc(p: PageImage, raw = false): string {
		const kind = raw ? '&kind=original' : '';
		const crop = applyCrop && !raw ? '&crop=1' : '';
		const bust = pageCacheBust[p.id] ?? cacheBust;
		return `/api/images/${p.id}/preview?w=1080${crop}${kind}&t=${bust}`;
	}

	function regionQcWarning(r: Region): string | null {
		if (r.status === 'NEEDS_REVIEW') return 'Perlu Review';
		if (r.status === 'PRESERVED') return 'Teks Asli Dipertahankan';
		const fs = Number(r.metadata?.editor_font_size ?? r.metadata?.font_size ?? 0);
		if (fs > 0 && fs < 14) return `Font Kecil (${fs}px)`;
		const src = (r.source_text || '').trim();
		const tl = (r.translation || '').trim();
		if (
			src.length >= 12 &&
			tl.length >= 12 &&
			src.toLowerCase() === tl.toLowerCase() &&
			/\b(the|you|what|this|that|with|from|your|have|will|don't|can't|aren't|because)\b/i.test(
				src
			)
		) {
			return 'Tampak Belum Diterjemahkan';
		}
		return null;
	}

	let activePageRegions = $derived(
		pages[activePageIdx] ? (regionsByPage[pages[activePageIdx].id] ?? []) : []
	);
	let activePageQcIssues = $derived(
		activePageRegions.filter((r) => regionQcWarning(r) !== null)
	);

	async function ensureRegionsLoaded(pageId: string, force = false) {
		if (!pageId) return;
		if (!force && (regionsByPage[pageId] !== undefined || loadingRegionPageIds[pageId])) return;
		loadingRegionPageIds = { ...loadingRegionPageIds, [pageId]: true };
		try {
			const list = await apiFetch<Region[]>(`/images/${pageId}/regions`);
			regionsByPage = { ...regionsByPage, [pageId]: list ?? [] };
		} catch {
			// Ignore transient fetch failures
		} finally {
			const next = { ...loadingRegionPageIds };
			delete next[pageId];
			loadingRegionPageIds = next;
		}
	}

	function loadNearbyRegions(centerIdx: number) {
		for (let i = Math.max(0, centerIdx - 1); i <= Math.min(pages.length - 1, centerIdx + 1); i++) {
			const pg = pages[i];
			if (pg) {
				ensureRegionsLoaded(pg.id);
			}
		}
	}

	function toggleInlineEditMode() {
		inlineEditMode = !inlineEditMode;
		if (inlineEditMode) {
			showOriginal = false;
			peekingRaw = false;
			loadNearbyRegions(activePageIdx);
		} else {
			editingTarget = null;
		}
	}

	function openInlineEditor(page: PageImage, pageIdx: number, region: Region, e?: Event) {
		e?.stopPropagation();
		editingTarget = { pageId: page.id, pageIdx, region };
		formTl = region.translation ?? '';
		formFs = Math.max(
			10,
			Math.min(72, Math.round(Number(region.metadata?.editor_font_size ?? region.metadata?.font_size ?? 18)))
		);
		const al = region.metadata?.editor_alignment;
		formAlign = al === 'left' || al === 'right' ? al : 'center';
		const st = region.metadata?.editor_font_style;
		formStyle = st === 'italic' || st === 'bold_italic' ? st : 'roman';
		confirmDeleteInline = false;
	}

	function jumpToNextQcIssue() {
		if (activePageQcIssues.length === 0) return;
		const pg = pages[activePageIdx];
		if (!pg) return;
		const curId = editingTarget?.region.id;
		const idx = curId ? activePageQcIssues.findIndex((r) => r.id === curId) : -1;
		const next = activePageQcIssues[(idx + 1) % activePageQcIssues.length];
		if (next) {
			openInlineEditor(pg, activePageIdx, next);
		}
	}

	async function saveAndRenderInline() {
		if (!editingTarget || savingInline) return;
		const { pageId, region } = editingTarget;
		savingInline = true;
		try {
			const ls = Number(region.metadata?.editor_line_spacing ?? 0.05);
			const updated = await apiFetch<Region>(`/regions/${region.id}`, {
				method: 'PATCH',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					translation: formTl,
					x: region.bbox.x,
					y: region.bbox.y,
					width: region.bbox.width,
					height: region.bbox.height,
					fontSize: Number(formFs),
					lineSpacing: ls,
					alignment: formAlign,
					fontStyle: formStyle
				})
			});
			await apiFetch(`/images/${pageId}/render`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ regionId: region.id })
			});
			const mergedRegion: Region = {
				...region,
				...updated,
				translation: formTl,
				status: 'TYPESET',
				metadata: {
					...region.metadata,
					...updated.metadata,
					editor_font_size: Number(formFs),
					editor_alignment: formAlign,
					editor_font_style: formStyle
				}
			};
			regionsByPage = {
				...regionsByPage,
				[pageId]: (regionsByPage[pageId] ?? []).map((r) =>
					r.id === region.id ? mergedRegion : r
				)
			};
			editingTarget = { ...editingTarget, region: mergedRegion };
			pageCacheBust = { ...pageCacheBust, [pageId]: Date.now() };
			flashFeedback('Balon disimpan & dirender ulang.');
		} catch (err) {
			flashFeedback(
				err instanceof Error ? err.message : 'Gagal menyimpan & render balon.',
				'err'
			);
		} finally {
			savingInline = false;
		}
	}

	async function deleteInlineRegion() {
		if (!editingTarget || deletingInline) return;
		if (!confirmDeleteInline) {
			confirmDeleteInline = true;
			return;
		}
		const { pageId, region } = editingTarget;
		deletingInline = true;
		try {
			await apiFetch(`/regions/${region.id}`, { method: 'DELETE' });
			regionsByPage = {
				...regionsByPage,
				[pageId]: (regionsByPage[pageId] ?? []).filter((r) => r.id !== region.id)
			};
			pageCacheBust = { ...pageCacheBust, [pageId]: Date.now() };
			editingTarget = null;
			confirmDeleteInline = false;
			flashFeedback('Balon dihapus & latar dipulihkan.');
		} catch (err) {
			flashFeedback(err instanceof Error ? err.message : 'Gagal menghapus balon.', 'err');
		} finally {
			deletingInline = false;
		}
	}

	function boxStyleForRegion(p: PageImage, r: Region): string | null {
		const nat = imgNaturalDims[p.id];
		const fullW = p.width || nat?.w || 0;
		const fullH = p.height || nat?.h || 0;
		if (fullW <= 0 || fullH <= 0) return null;
		const cropTop = applyCrop ? Number(p.crop_top || 0) : 0;
		const cropBottom = applyCrop ? Number(p.crop_bottom || 0) : 0;
		const visH = Math.max(1, fullH - cropTop - cropBottom);
		const ry = r.bbox.y - cropTop;
		if (ry + r.bbox.height <= 0 || ry >= visH) return null;

		const leftPct = Math.max(0, (r.bbox.x / fullW) * 100);
		const topPct = Math.max(0, (ry / visH) * 100);
		const widthPct = Math.min(100 - leftPct, (r.bbox.width / fullW) * 100);
		const heightPct = Math.min(100 - topPct, (r.bbox.height / visH) * 100);
		return `left:${leftPct.toFixed(2)}%;top:${topPct.toFixed(2)}%;width:${widthPct.toFixed(2)}%;height:${heightPct.toFixed(2)}%;`;
	}

	function handleScroll() {
		if (!scrollEl) return;
		const maxScroll = Math.max(1, scrollEl.scrollHeight - scrollEl.clientHeight);
		scrollProgress = Math.min(100, Math.max(0, (scrollEl.scrollTop / maxScroll) * 100));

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
		if (found !== activePageIdx) {
			activePageIdx = found;
			if (inlineEditMode) {
				loadNearbyRegions(found);
			}
		}
	}

	function jumpToPage(index: number, behavior: ScrollBehavior = 'smooth') {
		const clamped = Math.max(0, Math.min(pages.length - 1, index));
		activePageIdx = clamped;
		if (inlineEditMode) {
			loadNearbyRegions(clamped);
		}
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

	function isTypingTarget(target: EventTarget | null): boolean {
		if (!(target instanceof HTMLElement)) return false;
		const tag = target.tagName;
		return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || target.isContentEditable;
	}

	function onKeyDown(e: KeyboardEvent) {
		if (e.key === 'Escape') {
			if (editingTarget) {
				editingTarget = null;
				return;
			}
			if (document.fullscreenElement) {
				document.exitFullscreen().catch(() => {});
			} else {
				onClose();
			}
			return;
		}
		if (isTypingTarget(e.target)) {
			if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && editingTarget) {
				e.preventDefault();
				saveAndRenderInline();
			}
			return;
		}
		if (e.key === 'h' || e.key === 'H') {
			showHud = !showHud;
		} else if (e.key === 'r' || e.key === 'R') {
			showOriginal = !showOriginal;
		} else if (e.key === 'e' || e.key === 'E') {
			toggleInlineEditMode();
		} else if (e.key === 'f' || e.key === 'F') {
			toggleBrowserFullscreen();
		} else if (e.code === 'Space' && !e.repeat) {
			e.preventDefault();
			peekingRaw = true;
		} else if (e.key === 'ArrowRight') {
			jumpToPage(activePageIdx + 1);
		} else if (e.key === 'ArrowLeft') {
			jumpToPage(activePageIdx - 1);
		}
	}

	function onKeyUp(e: KeyboardEvent) {
		if (e.code === 'Space' && peekingRaw) {
			peekingRaw = false;
		}
	}

	$effect(() => {
		const enabled = inlineEditMode;
		const idx = activePageIdx;
		if (!enabled) return;
		untrack(() => {
			loadNearbyRegions(idx);
		});
	});

	onMount(async () => {
		document.body.style.overflow = 'hidden';
		window.addEventListener('keydown', onKeyDown);
		window.addEventListener('keyup', onKeyUp);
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
		window.removeEventListener('keyup', onKeyUp);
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

	<!-- Floating Peek-RAW Status Pill when holding Space or Intip RAW -->
	{#if peekingRaw}
		<div class="pointer-events-none fixed top-16 left-1/2 z-[65] -translate-x-1/2 rounded-full border border-amber-400/50 bg-amber-500/20 px-4 py-1 font-mono text-xs font-bold text-amber-200 shadow-lg backdrop-blur-md">
			MENGINTIP RAW ASLI — Lepas untuk kembali
		</div>
	{/if}

	<!-- Inline Toast Feedback -->
	{#if inlineFeedback}
		<div
			class="fixed top-16 right-4 z-[70] flex items-center gap-2 rounded-xl border px-3.5 py-2 text-xs font-medium shadow-xl backdrop-blur-md {inlineFeedback.kind ===
			'err'
				? 'border-rose-500/40 bg-rose-950/90 text-rose-200'
				: 'border-emerald-500/40 bg-emerald-950/90 text-emerald-200'}"
		>
			{#if inlineFeedback.kind === 'ok'}
				<Check class="h-3.5 w-3.5" />
			{:else}
				<AlertTriangle class="h-3.5 w-3.5" />
			{/if}
			<span>{inlineFeedback.msg}</span>
		</div>
	{/if}

	<!-- Auto-Hide Floating Top HUD -->
	<header
		class="fixed top-0 right-0 left-0 z-50 flex flex-wrap items-center justify-between gap-2 border-b border-white/[0.08] bg-[#0B0B0D]/92 px-4 py-2.5 backdrop-blur-md transition-all duration-200 {showHud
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
						Halaman {activePageIdx + 1} / {pages.length} · {Math.round(scrollProgress)}% · {showingRawNow
							? 'RAW ASLI'
							: inlineEditMode
								? 'MODE EDIT CEPAT'
								: 'TERJEMAHAN'}
					</p>
				{/if}
			</div>
		</div>

		<div class="flex flex-wrap items-center gap-1.5">
			<!-- Hold-to-Peek RAW button (zero-flicker overlay) -->
			<button
				type="button"
				onpointerdown={() => (peekingRaw = true)}
				onpointerup={() => (peekingRaw = false)}
				onpointerleave={() => (peekingRaw = false)}
				onpointercancel={() => (peekingRaw = false)}
				class="inline-flex select-none items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition {peekingRaw
					? 'border-amber-400 bg-amber-500/25 text-amber-200'
					: 'border-white/[0.08] bg-[#131317] text-zinc-200 hover:border-amber-500/40 hover:text-amber-200'}"
				title="Tahan tombol ini atau tahan Spasi untuk mengintip RAW asli"
			>
				<Eye class="h-3.5 w-3.5 text-amber-400" />
				<span class="hidden sm:inline">Tahan: Intip RAW</span>
				<span class="sm:hidden">Intip</span>
			</button>

			<!-- Toggle RAW vs Translated -->
			<button
				type="button"
				onclick={() => (showOriginal = !showOriginal)}
				class="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition {showOriginal
					? 'border-amber-500/50 bg-amber-500/15 text-amber-300'
					: 'border-white/[0.08] bg-[#131317] text-zinc-300 hover:border-white/[0.12] hover:text-white'}"
				title="Kunci tampilan Raw vs Terjemahan (R)"
			>
				<Layers class="h-3.5 w-3.5" />
				<span>{showOriginal ? 'Raw Asli' : 'Terjemahan'}</span>
			</button>

			<!-- Inline Bubble Quick-Edit Toggle -->
			<button
				type="button"
				onclick={toggleInlineEditMode}
				class="inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-semibold transition {inlineEditMode
					? 'border-emerald-500/50 bg-emerald-500/18 text-emerald-200'
					: 'border-white/[0.08] bg-[#131317] text-zinc-200 hover:border-emerald-500/40 hover:text-white'}"
				title="Klik langsung balon di Reader untuk edit cepat & render ulang (E)"
			>
				<MessageSquareText class="h-3.5 w-3.5 {inlineEditMode ? 'text-emerald-300' : 'text-[#E5484D]'}" />
				<span>{inlineEditMode ? 'Edit Cepat: ON' : 'Edit Balon'}</span>
			</button>

			<!-- QC Issue Jumper when Inline Edit is ON and active page has flagged bubbles -->
			{#if inlineEditMode && activePageQcIssues.length > 0}
				<button
					type="button"
					onclick={jumpToNextQcIssue}
					class="inline-flex items-center gap-1 rounded-lg border border-amber-500/40 bg-amber-500/15 px-2.5 py-1.5 text-xs font-semibold text-amber-200 hover:bg-amber-500/25"
					title="Lompat ke balon yang perlu dicek di halaman ini"
				>
					<AlertTriangle class="h-3.5 w-3.5" />
					<span>{activePageQcIssues.length} Perlu Cek</span>
				</button>
			{/if}

			<!-- Crop Toggle -->
			<button
				type="button"
				onclick={() => (applyCrop = !applyCrop)}
				class="hidden items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition md:inline-flex {applyCrop
					? 'border-[#E5484D]/50 bg-[#E5484D]/14 text-[#FF8A8E]'
					: 'border-white/[0.08] bg-[#131317] text-zinc-300 hover:border-white/[0.12] hover:text-white'}"
				title="Terapkan crop vertikal"
			>
				<Crop class="h-3.5 w-3.5" />
				<span>Crop</span>
			</button>

			<!-- Reading Width Control -->
			<div class="hidden items-center rounded-lg border border-white/[0.08] bg-[#131317] p-0.5 text-xs lg:inline-flex">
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
					class="hidden items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-[#E5484D]/50 hover:text-white xl:inline-flex"
					title="Buka Editor Penuh untuk halaman ini"
				>
					<PenSquare class="h-3.5 w-3.5 text-[#E5484D]" />
					<span>Editor Penuh</span>
				</button>
			{/if}

			<a
				href={downloadUrl}
				class="hidden items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-white/[0.12] hover:text-white xl:inline-flex"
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
			<!-- Click/tap comic strip to toggle HUD like Webtoon app (unless in inline edit mode) -->
			<!-- svelte-ignore a11y_click_events_have_key_events -->
			<!-- svelte-ignore a11y_no_static_element_interactions -->
			<div
				onclick={() => {
					if (!inlineEditMode) showHud = !showHud;
				}}
				class="mx-auto w-full pt-14 pb-32 transition-[max-width] duration-200 {inlineEditMode
					? 'cursor-default'
					: 'cursor-pointer'}"
				style="max-width: {containerMaxWidth};"
			>
				{#if inlineEditMode}
					<div
						onclick={(e) => e.stopPropagation()}
						class="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-xl border border-emerald-500/30 bg-emerald-950/35 px-3.5 py-2 text-xs text-emerald-200"
					>
						<span>
							<strong>Mode Edit Cepat Aktif:</strong> Klik kotak balon mana saja langsung di gambar untuk koreksi teks &amp; render ulang tanpa keluar dari Reader.
						</span>
						<span class="font-mono text-[11px] text-emerald-300/80">
							Pintasan: Tahan Spasi = Intip RAW · E = Edit · Esc = Tutup
						</span>
					</div>
				{/if}

				<div class="flex flex-col gap-0 leading-none shadow-2xl shadow-black">
					{#each pages as p, idx (p.id)}
						<section
							bind:this={pageEls[idx]}
							class="relative w-full bg-[#0B0B0D]"
							data-page-index={idx}
						>
							<!-- Base Translated Image (stays mounted for zero-flicker scroll) -->
							<img
								src={pageSrc(p, false)}
								alt="{comicTitle} Ch.{chapterLabel} — Halaman {idx + 1}"
								loading={idx <= 1 ? 'eager' : 'lazy'}
								decoding="async"
								onload={(e) => {
									const el = e.currentTarget as HTMLImageElement;
									if (el.naturalWidth > 0 && el.naturalHeight > 0 && !imgNaturalDims[p.id]) {
										imgNaturalDims = {
											...imgNaturalDims,
											[p.id]: { w: el.naturalWidth, h: el.naturalHeight }
										};
									}
								}}
								class="block h-auto w-full select-none"
							/>

							<!-- Zero-Flicker RAW Overlay (only loads when peeking or showOriginal is active) -->
							{#if showingRawNow}
								<img
									src={pageSrc(p, true)}
									alt="RAW Asli — Halaman {idx + 1}"
									loading="eager"
									decoding="async"
									class="pointer-events-none absolute inset-0 h-full w-full object-contain bg-[#0B0B0D] select-none"
								/>
							{/if}

							<!-- Interactive Bubble Hotspots for Inline Quick-Edit -->
							{#if inlineEditMode && !showingRawNow && regionsByPage[p.id]}
								<div class="pointer-events-none absolute inset-0 z-10">
									{#each regionsByPage[p.id] as reg (reg.id)}
										{@const styleStr = boxStyleForRegion(p, reg)}
										{#if styleStr}
											{@const qcWarn = regionQcWarning(reg)}
											{@const isSelected = editingTarget?.region.id === reg.id}
											<button
												type="button"
												onclick={(e) => openInlineEditor(p, idx, reg, e)}
												style={styleStr}
												title={qcWarn
													? `${qcWarn} — Klik untuk edit cepat`
													: `Klik untuk edit: ${(reg.translation || reg.source_text || '').slice(0, 60)}`}
												class="pointer-events-auto absolute rounded-md border-2 transition-all {isSelected
													? 'z-20 border-[#E5484D] bg-[#E5484D]/22 shadow-[0_0_0_2px_rgba(229,72,77,0.4)]'
													: qcWarn
														? 'border-amber-400/90 bg-amber-400/18 hover:bg-amber-400/28'
														: 'border-emerald-400/55 bg-emerald-400/8 hover:border-emerald-300 hover:bg-emerald-400/20'}"
											>
												{#if qcWarn}
													<span class="pointer-events-none absolute -top-5 left-0 whitespace-nowrap rounded bg-amber-500 px-1.5 py-0.5 font-mono text-[9px] font-bold text-black shadow">
														{qcWarn}
													</span>
												{/if}
											</button>
										{/if}
									{/each}
								</div>
							{/if}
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
						{pages.length} halaman selesai dibaca · Mode {showingRawNow ? 'Raw Asli' : 'Terjemahan'}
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

	<!-- Floating Inline Bubble Quick-Edit Drawer (right inside Webtoon Reader) -->
	{#if editingTarget}
		{@const activeWarn = regionQcWarning(editingTarget.region)}
		<div
			class="fixed right-4 bottom-20 left-4 z-[65] mx-auto max-w-lg rounded-2xl border border-white/15 bg-[#121217]/96 p-4 shadow-2xl shadow-black/80 backdrop-blur-xl sm:left-auto sm:w-[420px]"
		>
			<div class="flex items-start justify-between gap-3">
				<div class="min-w-0">
					<div class="flex flex-wrap items-center gap-2">
						<span class="text-xs font-bold text-white">
							Edit Cepat Balon (Hal {editingTarget.pageIdx + 1})
						</span>
						{#if activeWarn}
							<span class="rounded-full bg-amber-500/20 px-2 py-0.5 text-[10px] font-semibold text-amber-300">
								{activeWarn}
							</span>
						{/if}
					</div>
					{#if editingTarget.region.source_text}
						<p class="mt-1 line-clamp-2 rounded-lg bg-white/[0.04] px-2.5 py-1.5 font-mono text-[11px] text-zinc-400">
							RAW: {editingTarget.region.source_text}
						</p>
					{/if}
				</div>
				<button
					type="button"
					onclick={() => (editingTarget = null)}
					class="rounded-lg p-1 text-zinc-400 hover:bg-white/10 hover:text-white"
					title="Tutup panel edit (Esc)"
				>
					<X class="h-4 w-4" />
				</button>
			</div>

			<div class="mt-3 space-y-3">
				<div>
					<div class="mb-1 flex items-center justify-between text-[11px] text-zinc-400">
						<span>Terjemahan Indonesia</span>
						<span class="font-mono text-[10px] text-zinc-500">Ctrl+Enter simpan</span>
					</div>
					<textarea
						bind:value={formTl}
						rows="3"
						placeholder="Ketik terjemahan baru (kosongkan untuk menghapus teks saja)..."
						class="w-full rounded-xl border border-white/12 bg-[#09090C] px-3 py-2 text-xs text-white outline-none focus:border-[#E5484D]"
					></textarea>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-2 text-xs">
					<!-- Font Size Stepper -->
					<div class="flex items-center gap-1 rounded-lg border border-white/10 bg-[#09090C] p-1">
						<button
							type="button"
							onclick={() => (formFs = Math.max(10, formFs - 1))}
							class="rounded p-1 text-zinc-400 hover:bg-white/10 hover:text-white"
						>
							<Minus class="h-3 w-3" />
						</button>
						<input
							type="number"
							min="10"
							max="72"
							bind:value={formFs}
							class="w-10 bg-transparent text-center font-mono text-xs text-white outline-none"
						/>
						<button
							type="button"
							onclick={() => (formFs = Math.min(72, formFs + 1))}
							class="rounded p-1 text-zinc-400 hover:bg-white/10 hover:text-white"
						>
							<Plus class="h-3 w-3" />
						</button>
					</div>

					<!-- Alignment -->
					<div class="flex items-center gap-0.5 rounded-lg border border-white/10 bg-[#09090C] p-1">
						<button
							type="button"
							onclick={() => (formAlign = 'left')}
							class="rounded p-1 {formAlign === 'left' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
							title="Rata Kiri"
						>
							<AlignLeft class="h-3.5 w-3.5" />
						</button>
						<button
							type="button"
							onclick={() => (formAlign = 'center')}
							class="rounded p-1 {formAlign === 'center' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
							title="Rata Tengah"
						>
							<AlignCenter class="h-3.5 w-3.5" />
						</button>
						<button
							type="button"
							onclick={() => (formAlign = 'right')}
							class="rounded p-1 {formAlign === 'right' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
							title="Rata Kanan"
						>
							<AlignRight class="h-3.5 w-3.5" />
						</button>
					</div>

					<!-- Font Style -->
					<select
						bind:value={formStyle}
						class="rounded-lg border border-white/10 bg-[#09090C] px-2.5 py-1.5 text-[11px] text-zinc-200 outline-none focus:border-[#E5484D]"
					>
						<option value="roman">Normal</option>
						<option value="italic">Miring</option>
						<option value="bold_italic">Tebal Miring</option>
					</select>
				</div>

				<div class="flex flex-wrap items-center justify-between gap-2 border-t border-white/[0.08] pt-3">
					<div class="flex items-center gap-1.5">
						<button
							type="button"
							disabled={deletingInline}
							onclick={deleteInlineRegion}
							class="inline-flex items-center gap-1 rounded-lg border px-2.5 py-1.5 text-[11px] font-medium transition {confirmDeleteInline
								? 'border-rose-500 bg-rose-600 text-white'
								: 'border-white/10 bg-[#18181E] text-zinc-400 hover:border-rose-500/40 hover:text-rose-300'}"
							title="Hapus balon & pulihkan gambar latar"
						>
							{#if deletingInline}
								<Loader2 class="h-3.5 w-3.5 animate-spin" />
							{:else}
								<Trash2 class="h-3.5 w-3.5" />
							{/if}
							<span>{confirmDeleteInline ? 'Yakin Hapus?' : 'Hapus'}</span>
						</button>

						{#if onEditPage}
							<button
								type="button"
								onclick={() => {
									const pg = pages[editingTarget!.pageIdx];
									if (pg) onEditPage?.(pg.job_id || job?.id || '', pg.id);
								}}
								class="inline-flex items-center gap-1 rounded-lg border border-white/10 bg-[#18181E] px-2.5 py-1.5 text-[11px] text-zinc-300 hover:text-white"
								title="Pindah ke Editor Penuh untuk geser/ubah ukuran kotak"
							>
								<PenSquare class="h-3 w-3" />
								<span>Editor Penuh</span>
							</button>
						{/if}
					</div>

					<button
						type="button"
						disabled={savingInline}
						onclick={saveAndRenderInline}
						class="inline-flex items-center gap-1.5 rounded-xl bg-[#E5484D] px-4 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A] disabled:opacity-50"
					>
						{#if savingInline}
							<Loader2 class="h-3.5 w-3.5 animate-spin" />
							Merender...
						{:else}
							<Check class="h-3.5 w-3.5" />
							Simpan &amp; Render
						{/if}
					</button>
				</div>
			</div>
		</div>
	{/if}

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
