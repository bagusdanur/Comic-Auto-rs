<script lang="ts">
	import {
		ChevronLeft,
		ChevronRight,
		Download,
		Eye,
		Crop,
		AlignLeft,
		AlignCenter,
		AlignRight,
		Save,
		Loader2,
		ScanText,
		ZoomIn,
		ZoomOut,
		Layers,
		Maximize2,
		Plus,
		Trash2,
		X
	} from 'lucide-svelte';
	import { apiFetch, type BBox, type Job, type PageImage, type Region } from '$lib/api';

	type FontStyle = 'roman' | 'italic' | 'bold_italic';
	type ResizeHandle = 'nw' | 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w';

	interface DragState {
		mode: 'move' | 'resize' | 'draw';
		regionId?: string;
		handle?: ResizeHandle;
		startClientX: number;
		startClientY: number;
		startImgX: number;
		startImgY: number;
		startBBox?: BBox;
		currentRect?: BBox;
		moved: boolean;
	}

	const HANDLES: Array<{ id: ResizeHandle; cls: string; cursor: string }> = [
		{ id: 'nw', cls: '-top-1.5 -left-1.5', cursor: 'nwse-resize' },
		{ id: 'n', cls: '-top-1.5 left-1/2 -translate-x-1/2', cursor: 'ns-resize' },
		{ id: 'ne', cls: '-top-1.5 -right-1.5', cursor: 'nesw-resize' },
		{ id: 'e', cls: 'top-1/2 -right-1.5 -translate-y-1/2', cursor: 'ew-resize' },
		{ id: 'se', cls: '-bottom-1.5 -right-1.5', cursor: 'nwse-resize' },
		{ id: 's', cls: '-bottom-1.5 left-1/2 -translate-x-1/2', cursor: 'ns-resize' },
		{ id: 'sw', cls: '-bottom-1.5 -left-1.5', cursor: 'nesw-resize' },
		{ id: 'w', cls: 'top-1/2 -left-1.5 -translate-y-1/2', cursor: 'ew-resize' }
	];

	let {
		jobs,
		initialJobId = '',
		initialPageId = '',
		onOpenReader,
		onNotify
	}: {
		jobs: Job[];
		initialJobId?: string;
		initialPageId?: string;
		onOpenReader?: (job: Job, pageIndex: number) => void;
		onNotify: (msg: string, kind?: 'ok' | 'err') => void;
	} = $props();

	let selectedJobId = $state('');
	let pages = $state<PageImage[]>([]);
	let selectedPageId = $state('');
	let regions = $state<Region[]>([]);
	let selectedRegionId = $state<string | null>(null);
	let webtoonCropMode = $state(false);
	let drawMode = $state(false);
	let zoomPct = $state(100);
	let cacheBust = $state(Date.now());
	let savingRegion = $state(false);
	let creatingRegion = $state(false);
	let deletingRegion = $state(false);
	let confirmDeleteId = $state<string | null>(null);
	let savingCrop = $state(false);
	let imgEl: HTMLImageElement | null = $state(null);
	let imgDisplaySize = $state({ w: 0, h: 0 });
	let dragState = $state<DragState | null>(null);

	// Editable existing region form state
	let formTl = $state('');
	let formX = $state(0);
	let formY = $state(0);
	let formW = $state(100);
	let formH = $state(40);
	let formFs = $state(20);
	let formLs = $state(0.05);
	let formAlign = $state<'left' | 'center' | 'right'>('center');
	let formStyle = $state<FontStyle>('roman');

	// Draft manual bubble state
	let draftBBox = $state<BBox | null>(null);
	let draftTl = $state('');
	let draftFs = $state(22);
	let draftLs = $state(0.05);
	let draftAlign = $state<'left' | 'center' | 'right'>('center');
	let draftStyle = $state<FontStyle>('roman');
	let draftCleanBg = $state(true);

	// Crop form state
	let cropTop = $state(0);
	let cropBottom = $state(0);

	let reviewableJobs = $derived(
		jobs.filter((j) => j.status === 'COMPLETED' || j.status === 'REVIEW')
	);
	let currentJob = $derived(reviewableJobs.find((j) => j.id === selectedJobId) ?? null);
	let currentPage = $derived(pages.find((p) => p.id === selectedPageId) ?? null);
	let currentPageIndex = $derived(pages.findIndex((p) => p.id === selectedPageId));
	let selectedRegion = $derived(regions.find((r) => r.id === selectedRegionId) ?? null);

	$effect(() => {
		if (initialJobId && initialJobId !== selectedJobId) {
			selectedJobId = initialJobId;
			loadPages(initialJobId, initialPageId);
		} else if (
			initialPageId &&
			pages.some((p) => p.id === initialPageId) &&
			selectedPageId !== initialPageId
		) {
			selectPage(initialPageId);
		} else if (!selectedJobId && reviewableJobs.length > 0) {
			selectedJobId = reviewableJobs[0].id;
			loadPages(reviewableJobs[0].id);
		}
	});

	// Keep overlay box coordinates locked to actual rendered image dimensions across zoom/resize.
	$effect(() => {
		const el = imgEl;
		if (!el || typeof ResizeObserver === 'undefined') return;
		const ro = new ResizeObserver(() => updateImgMetrics());
		ro.observe(el);
		return () => ro.disconnect();
	});

	// Global pointer listeners during drag / resize / draw with clean teardown.
	$effect(() => {
		if (!dragState) return;
		const onMove = (e: PointerEvent) => handlePointerMove(e);
		const onUp = () => handlePointerUp();
		window.addEventListener('pointermove', onMove);
		window.addEventListener('pointerup', onUp);
		window.addEventListener('pointercancel', onUp);
		return () => {
			window.removeEventListener('pointermove', onMove);
			window.removeEventListener('pointerup', onUp);
			window.removeEventListener('pointercancel', onUp);
		};
	});

	function updateImgMetrics() {
		if (!imgEl) return;
		imgDisplaySize = { w: imgEl.clientWidth, h: imgEl.clientHeight };
	}

	function clientToImg(clientX: number, clientY: number): { x: number; y: number } {
		if (!imgEl || !currentPage?.width || !currentPage?.height) return { x: 0, y: 0 };
		const rect = imgEl.getBoundingClientRect();
		const sx = currentPage.width / Math.max(1, rect.width);
		const sy = currentPage.height / Math.max(1, rect.height);
		return {
			x: Math.max(0, Math.min(currentPage.width, (clientX - rect.left) * sx)),
			y: Math.max(0, Math.min(currentPage.height, (clientY - rect.top) * sy))
		};
	}

	function clampBBox(b: BBox): BBox {
		const pw = currentPage?.width ?? 10000;
		const ph = currentPage?.height ?? 10000;
		const w = Math.max(12, Math.min(pw, Math.round(b.width)));
		const h = Math.max(12, Math.min(ph, Math.round(b.height)));
		const x = Math.max(0, Math.min(pw - w, Math.round(b.x)));
		const y = Math.max(0, Math.min(ph - h, Math.round(b.y)));
		return { x, y, width: w, height: h };
	}

	function startMoveRegion(e: PointerEvent, r: Region) {
		if (drawMode || e.button !== 0) return;
		e.stopPropagation();
		e.preventDefault();
		selectRegion(r);
		dragState = {
			mode: 'move',
			regionId: r.id,
			startClientX: e.clientX,
			startClientY: e.clientY,
			startImgX: 0,
			startImgY: 0,
			startBBox: { ...r.bbox },
			currentRect: { ...r.bbox },
			moved: false
		};
	}

	function startResizeRegion(e: PointerEvent, r: Region, handle: ResizeHandle) {
		if (drawMode || e.button !== 0) return;
		e.stopPropagation();
		e.preventDefault();
		dragState = {
			mode: 'resize',
			regionId: r.id,
			handle,
			startClientX: e.clientX,
			startClientY: e.clientY,
			startImgX: 0,
			startImgY: 0,
			startBBox: { ...r.bbox },
			currentRect: { ...r.bbox },
			moved: false
		};
	}

	function startDrawRect(e: PointerEvent) {
		if (!drawMode || webtoonCropMode || e.button !== 0 || !currentPage?.width || !currentPage?.height)
			return;
		e.preventDefault();
		const pt = clientToImg(e.clientX, e.clientY);
		dragState = {
			mode: 'draw',
			startClientX: e.clientX,
			startClientY: e.clientY,
			startImgX: pt.x,
			startImgY: pt.y,
			currentRect: { x: Math.round(pt.x), y: Math.round(pt.y), width: 0, height: 0 },
			moved: false
		};
	}

	function handlePointerMove(e: PointerEvent) {
		const d = dragState;
		if (!d || !imgEl || !currentPage?.width || !currentPage?.height) return;
		const dist = Math.hypot(e.clientX - d.startClientX, e.clientY - d.startClientY);
		const moved = d.moved || dist > 2;

		if (d.mode === 'draw') {
			const pt = clientToImg(e.clientX, e.clientY);
			const x = Math.round(Math.min(d.startImgX, pt.x));
			const y = Math.round(Math.min(d.startImgY, pt.y));
			const width = Math.round(Math.abs(pt.x - d.startImgX));
			const height = Math.round(Math.abs(pt.y - d.startImgY));
			dragState = { ...d, moved, currentRect: { x, y, width, height } };
			return;
		}

		if (!d.startBBox || !d.regionId) return;
		const rect = imgEl.getBoundingClientRect();
		const dx = (e.clientX - d.startClientX) * (currentPage.width / Math.max(1, rect.width));
		const dy = (e.clientY - d.startClientY) * (currentPage.height / Math.max(1, rect.height));
		const pw = currentPage.width;
		const ph = currentPage.height;

		let next: BBox;
		if (d.mode === 'move') {
			next = clampBBox({
				x: d.startBBox.x + dx,
				y: d.startBBox.y + dy,
				width: d.startBBox.width,
				height: d.startBBox.height
			});
		} else {
			let x1 = d.startBBox.x;
			let y1 = d.startBBox.y;
			let x2 = d.startBBox.x + d.startBBox.width;
			let y2 = d.startBBox.y + d.startBBox.height;
			const h = d.handle!;
			if (h.includes('w')) x1 = Math.max(0, Math.min(x2 - 12, d.startBBox.x + dx));
			if (h.includes('e')) x2 = Math.min(pw, Math.max(x1 + 12, d.startBBox.x + d.startBBox.width + dx));
			if (h.includes('n')) y1 = Math.max(0, Math.min(y2 - 12, d.startBBox.y + dy));
			if (h.includes('s')) y2 = Math.min(ph, Math.max(y1 + 12, d.startBBox.y + d.startBBox.height + dy));
			next = {
				x: Math.round(x1),
				y: Math.round(y1),
				width: Math.round(x2 - x1),
				height: Math.round(y2 - y1)
			};
		}

		dragState = { ...d, moved, currentRect: next };
		formX = next.x;
		formY = next.y;
		formW = next.width;
		formH = next.height;
	}

	function handlePointerUp() {
		const d = dragState;
		dragState = null;
		if (!d) return;

		if (d.mode === 'draw') {
			let box: BBox;
			if (!d.currentRect || d.currentRect.width < 12 || d.currentRect.height < 12) {
				// Single click drops a sensible 180x70 box centered at cursor
				box = clampBBox({
					x: d.startImgX - 90,
					y: d.startImgY - 35,
					width: 180,
					height: 70
				});
			} else {
				box = clampBBox(d.currentRect);
			}
			draftBBox = box;
			draftTl = '';
			draftCleanBg = true;
			draftStyle = 'roman';
			draftFs = 22;
			draftLs = 0.05;
			draftAlign = 'center';
			selectedRegionId = null;
			confirmDeleteId = null;
			drawMode = false;
			return;
		}

		if (d.moved && d.regionId && d.currentRect) {
			const finalRect = clampBBox(d.currentRect);
			regions = regions.map((r) => (r.id === d.regionId ? { ...r, bbox: finalRect } : r));
			formX = finalRect.x;
			formY = finalRect.y;
			formW = finalRect.width;
			formH = finalRect.height;
		}
	}

	async function loadPages(jobId: string, preferredPageId = '') {
		if (!jobId) {
			pages = [];
			selectedPageId = '';
			regions = [];
			return;
		}
		try {
			pages = await apiFetch<PageImage[]>(`/jobs/${jobId}/images`);
			if (pages.length > 0) {
				const target =
					preferredPageId && pages.some((p) => p.id === preferredPageId)
						? preferredPageId
						: pages[0].id;
				await selectPage(target);
			} else {
				selectedPageId = '';
				regions = [];
			}
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memuat halaman.', 'err');
		}
	}

	async function selectPage(imageId: string) {
		selectedPageId = imageId;
		selectedRegionId = null;
		draftBBox = null;
		drawMode = false;
		confirmDeleteId = null;
		cacheBust = Date.now();
		const pg = pages.find((p) => p.id === imageId);
		cropTop = pg?.crop_top ?? 0;
		cropBottom = pg?.crop_bottom ?? 0;
		try {
			regions = await apiFetch<Region[]>(`/images/${imageId}/regions`);
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memuat bubble.', 'err');
		}
	}

	function selectRegion(r: Region) {
		draftBBox = null;
		confirmDeleteId = null;
		selectedRegionId = r.id;
		formTl = r.translation ?? '';
		formX = r.bbox.x;
		formY = r.bbox.y;
		formW = r.bbox.width;
		formH = r.bbox.height;
		formFs = r.metadata?.editor_font_size ?? r.metadata?.font_size ?? 20;
		formLs = r.metadata?.editor_line_spacing ?? 0.05;
		formAlign = r.metadata?.editor_alignment ?? 'center';
		const rawStyle = r.metadata?.editor_font_style;
		formStyle =
			rawStyle === 'italic' || rawStyle === 'bold_italic' ? rawStyle : 'roman';
	}

	function syncFormBBoxToRegion() {
		if (!selectedRegionId) return;
		const next = clampBBox({ x: Number(formX), y: Number(formY), width: Number(formW), height: Number(formH) });
		regions = regions.map((r) => (r.id === selectedRegionId ? { ...r, bbox: next } : r));
	}

	async function saveAndRender() {
		if (!selectedRegion || !currentPage) return;
		savingRegion = true;
		try {
			const updated = await apiFetch<Region>(`/regions/${selectedRegion.id}`, {
				method: 'PATCH',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					translation: formTl,
					x: Number(formX),
					y: Number(formY),
					width: Number(formW),
					height: Number(formH),
					fontSize: Number(formFs),
					lineSpacing: Number(formLs),
					alignment: formAlign,
					fontStyle: formStyle
				})
			});
			await apiFetch(`/images/${currentPage.id}/render`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ regionId: selectedRegion.id })
			});
			regions = regions.map((r) =>
				r.id === selectedRegion.id
					? {
							...r,
							...updated,
							metadata: { ...updated.metadata, bbox: updated.bbox },
							status: 'TYPESET'
						}
					: r
			);
			cacheBust = Date.now();
			onNotify('Bubble berhasil disimpan dan di-render ulang.');
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal render bubble.', 'err');
		} finally {
			savingRegion = false;
		}
	}

	async function createManualRegion() {
		if (!currentPage || !draftBBox) return;
		if (!draftTl.trim()) {
			onNotify('Isi teks bubble terlebih dahulu.', 'err');
			return;
		}
		creatingRegion = true;
		try {
			const created = await apiFetch<Region>(`/images/${currentPage.id}/regions`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					translation: draftTl.trim(),
					x: draftBBox.x,
					y: draftBBox.y,
					width: draftBBox.width,
					height: draftBBox.height,
					fontSize: Number(draftFs),
					lineSpacing: Number(draftLs),
					alignment: draftAlign,
					fontStyle: draftStyle,
					cleanBackground: draftCleanBg
				})
			});
			regions = [...regions, created];
			pages = pages.map((p) =>
				p.id === currentPage.id ? { ...p, region_count: p.region_count + 1 } : p
			);
			draftBBox = null;
			selectRegion(created);
			cacheBust = Date.now();
			onNotify('Bubble baru berhasil dibuat dan di-render.');
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal membuat bubble baru.', 'err');
		} finally {
			creatingRegion = false;
		}
	}

	async function removeSelectedRegion() {
		if (!selectedRegion || !currentPage) return;
		if (confirmDeleteId !== selectedRegion.id) {
			confirmDeleteId = selectedRegion.id;
			return;
		}
		deletingRegion = true;
		try {
			const deletedId = selectedRegion.id;
			await apiFetch(`/regions/${deletedId}`, { method: 'DELETE' });
			regions = regions.filter((r) => r.id !== deletedId);
			pages = pages.map((p) =>
				p.id === currentPage.id ? { ...p, region_count: Math.max(0, p.region_count - 1) } : p
			);
			selectedRegionId = null;
			confirmDeleteId = null;
			cacheBust = Date.now();
			onNotify('Bubble dihapus dan area latar dipulihkan.');
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menghapus bubble.', 'err');
		} finally {
			deletingRegion = false;
		}
	}

	async function saveCrop(applyToAll: boolean) {
		if (!currentPage) return;
		savingCrop = true;
		try {
			const res = await apiFetch<{ appliedTo: number; archiveRebuilt: boolean }>(
				`/images/${currentPage.id}/crop`,
				{
					method: 'PATCH',
					headers: { 'Content-Type': 'application/json' },
					body: JSON.stringify({
						cropTop: Number(cropTop || 0),
						cropBottom: Number(cropBottom || 0),
						applyToAll
					})
				}
			);
			cacheBust = Date.now();
			onNotify(`Crop disimpan untuk ${res.appliedTo} halaman.`);
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menyimpan crop.', 'err');
		} finally {
			savingCrop = false;
		}
	}

	function stepPage(delta: number) {
		const next = currentPageIndex + delta;
		if (next >= 0 && next < pages.length) {
			selectPage(pages[next].id);
		}
	}

	function displayRectForRegion(r: Region): BBox {
		if (dragState && dragState.regionId === r.id && dragState.currentRect) {
			return dragState.currentRect;
		}
		return r.bbox;
	}

	let previewUrl = $derived(
		currentPage
			? `/api/images/${currentPage.id}/preview?w=960${webtoonCropMode ? '&crop=1' : ''}&t=${cacheBust}`
			: ''
	);
</script>

<div class="space-y-4">
	<!-- Top Editor Toolbar -->
	<div class="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-white/[0.08] bg-[#131317]/75 px-4 py-3">
		<div class="flex flex-wrap items-center gap-3">
			<select
				bind:value={selectedJobId}
				onchange={() => loadPages(selectedJobId)}
				class="max-w-xs rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
			>
				<option value="">Pilih job selesai...</option>
				{#each reviewableJobs as j}
					<option value={j.id}>
						{j.options?.comic_title || 'Tanpa Judul'} — Ch. {j.options?.chapter || '1'} ({j.id.slice(0, 8)})
					</option>
				{/each}
			</select>

			{#if pages.length > 0}
				<div class="flex items-center gap-1">
					<button
						type="button"
						disabled={currentPageIndex <= 0}
						onclick={() => stepPage(-1)}
						class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-1.5 text-zinc-300 hover:text-white disabled:opacity-35"
					>
						<ChevronLeft class="h-3.5 w-3.5" />
					</button>
					<select
						value={selectedPageId}
						onchange={(e) => selectPage((e.target as HTMLSelectElement).value)}
						class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
					>
						{#each pages as p, idx}
							<option value={p.id}>Hal {idx + 1} / {pages.length} ({p.region_count} bubble)</option>
						{/each}
					</select>
					<button
						type="button"
						disabled={currentPageIndex >= pages.length - 1}
						onclick={() => stepPage(1)}
						class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-1.5 text-zinc-300 hover:text-white disabled:opacity-35"
					>
						<ChevronRight class="h-3.5 w-3.5" />
					</button>
				</div>
			{/if}
		</div>

		<div class="flex flex-wrap items-center gap-2">
			{#if currentPage && !webtoonCropMode}
				<button
					type="button"
					onclick={() => {
						drawMode = !drawMode;
						if (drawMode) {
							draftBBox = null;
							confirmDeleteId = null;
						}
					}}
					class="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-semibold transition {drawMode
						? 'border-indigo-400 bg-[#E5484D] text-white'
						: 'border-[#E5484D]/40 bg-[#E5484D]/14 text-[#FF8A8E] hover:bg-[#F2555A]/25'}"
				>
					<Plus class="h-3.5 w-3.5" />
					{drawMode ? 'Batal Gambar' : 'Tambah Bubble'}
				</button>
			{/if}

			<div class="inline-flex items-center rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-0.5 text-xs">
				<button
					type="button"
					onclick={() => (zoomPct = Math.max(50, zoomPct - 15))}
					class="rounded p-1 text-zinc-400 hover:text-white"
					title="Perkecil"
				>
					<ZoomOut class="h-3.5 w-3.5" />
				</button>
				<span class="w-11 text-center font-mono text-[11px] text-zinc-300">{zoomPct}%</span>
				<button
					type="button"
					onclick={() => (zoomPct = Math.min(160, zoomPct + 15))}
					class="rounded p-1 text-zinc-400 hover:text-white"
					title="Perbesar"
				>
					<ZoomIn class="h-3.5 w-3.5" />
				</button>
			</div>

			<button
				type="button"
				onclick={() => {
					webtoonCropMode = !webtoonCropMode;
					drawMode = false;
					cacheBust = Date.now();
				}}
				class="inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition {webtoonCropMode
					? 'border-[#E5484D]/40 bg-[#E5484D]/14 text-[#FF8A8E]'
					: 'border-white/[0.08] bg-[#0B0B0D] text-zinc-300 hover:text-white'}"
			>
				<Eye class="h-3.5 w-3.5" />
				{webtoonCropMode ? 'Mode Webtoon (Crop)' : 'Mode Edit (Overlay)'}
			</button>

			{#if currentJob && pages.length > 0 && onOpenReader}
				<button
					type="button"
					onclick={() => onOpenReader?.(currentJob, Math.max(0, currentPageIndex))}
					class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-3 py-1.5 text-xs font-semibold text-white transition hover:bg-[#F2555A]"
					title="Buka mode baca Webtoon scroll layar penuh"
				>
					<Maximize2 class="h-3.5 w-3.5" />
					Baca Webtoon
				</button>
			{/if}

			{#if currentPage}
				<a
					href="/api/images/{currentPage.id}/download?t={cacheBust}"
					class="inline-flex items-center gap-1.5 rounded-lg bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-100 hover:bg-zinc-700"
				>
					<Download class="h-3.5 w-3.5" />
					WebP Halaman
				</a>
			{/if}
		</div>
	</div>

	<!-- Main Split Studio -->
	<div class="grid grid-cols-1 gap-5 lg:grid-cols-12">
		<!-- Canvas Stage -->
		<div class="lg:col-span-8">
			<div class="flex max-h-[78vh] justify-center overflow-auto rounded-xl border border-white/[0.08] bg-[#0B0B0D] p-4">
				{#if currentPage}
					<div class="relative inline-block" style="width: {zoomPct}%">
						<img
							bind:this={imgEl}
							src={previewUrl}
							alt={currentPage.filename}
							onload={updateImgMetrics}
							draggable="false"
							class="block h-auto w-full select-none rounded shadow-xl"
						/>
						{#if !webtoonCropMode && imgDisplaySize.w > 0 && currentPage.width && currentPage.height}
							{@const sx = imgDisplaySize.w / currentPage.width}
							{@const sy = imgDisplaySize.h / currentPage.height}
							<!-- Overlay layer for regions -->
							{#each regions as r, idx (r.id)}
								{@const isSel = selectedRegionId === r.id}
								{@const rect = displayRectForRegion(r)}
								<!-- svelte-ignore a11y_no_static_element_interactions -->
								<div
									onpointerdown={(e) => startMoveRegion(e, r)}
									title={r.translation || r.source_text || ''}
									style="left:{rect.x * sx}px; top:{rect.y * sy}px; width:{rect.width * sx}px; height:{rect.height * sy}px;"
									class="absolute touch-none select-none rounded-xs border-2 {drawMode
										? 'pointer-events-none opacity-60'
										: isSel
											? 'cursor-move z-20 border-amber-400 bg-amber-400/20 shadow-[0_0_0_2px_rgba(251,191,36,0.25)]'
											: r.status === 'NEEDS_REVIEW'
												? 'cursor-move z-10 border-rose-500 bg-rose-500/15 hover:bg-rose-500/25'
												: r.status === 'PRESERVED'
													? 'cursor-move z-10 border-zinc-400/60 bg-zinc-400/10 hover:border-zinc-200'
													: 'cursor-move z-10 border-sky-400/80 bg-sky-400/10 hover:border-indigo-300 hover:bg-indigo-400/20'}"
								>
									<span
										class="pointer-events-none absolute -top-4 left-0 rounded bg-[#0B0B0D]/90 px-1 font-mono text-[10px] text-zinc-200"
									>
										#{idx + 1}
									</span>
									{#if isSel && !drawMode}
										{#each HANDLES as h (h.id)}
											<div
												onpointerdown={(e) => startResizeRegion(e, r, h.id)}
												style="cursor: {h.cursor};"
												class="absolute h-3 w-3 touch-none rounded-xs border border-zinc-950 bg-amber-400 shadow {h.cls}"
											></div>
										{/each}
									{/if}
								</div>
							{/each}

							<!-- Draft rectangle preview (either actively drawing or placed) -->
							{#if dragState?.mode === 'draw' && dragState.currentRect}
								{@const dr = dragState.currentRect}
								<div
									style="left:{dr.x * sx}px; top:{dr.y * sy}px; width:{Math.max(2, dr.width * sx)}px; height:{Math.max(2, dr.height * sy)}px;"
									class="pointer-events-none absolute z-30 rounded-xs border-2 border-dashed border-indigo-400 bg-[#E5484D]/18"
								></div>
							{:else if draftBBox}
								<div
									style="left:{draftBBox.x * sx}px; top:{draftBBox.y * sy}px; width:{draftBBox.width * sx}px; height:{draftBBox.height * sy}px;"
									class="pointer-events-none absolute z-30 rounded-xs border-2 border-dashed border-indigo-400 bg-[#E5484D]/18"
								>
									<span class="absolute -top-4 left-0 rounded bg-[#E5484D] px-1.5 font-mono text-[10px] text-white">
										BARU
									</span>
								</div>
							{/if}

							<!-- Draw mode capture surface -->
							{#if drawMode}
								<!-- svelte-ignore a11y_no_static_element_interactions -->
								<div
									onpointerdown={startDrawRect}
									class="absolute inset-0 z-40 cursor-crosshair touch-none"
									title="Seret untuk menggambar kotak bubble baru, atau klik sekali untuk ukuran standar 180x70"
								></div>
							{/if}
						{/if}
					</div>
				{:else}
					<div class="flex flex-col items-center justify-center py-24 text-center">
						<ScanText class="mb-3 h-8 w-8 text-zinc-600" />
						<p class="text-sm font-medium text-zinc-300">Pilih job selesai untuk membuka Editor Bubble</p>
						<p class="mt-1 text-xs text-zinc-500">Geser, ubah ukuran, atau gambar bubble baru secara langsung di atas halaman.</p>
					</div>
				{/if}
			</div>
			{#if drawMode}
				<p class="mt-2 text-center text-xs text-[#FF8A8E]">
					Mode Tambah Bubble aktif: seret kotak di area gambar, atau klik sekali untuk membuat kotak 180x70 px.
				</p>
			{/if}
		</div>

		<!-- Right Inspector -->
		<div class="space-y-4 lg:col-span-4">
			<!-- Bubble Editor Card -->
			<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4">
				<div class="mb-3 flex items-center justify-between">
					<h3 class="flex items-center gap-2 text-xs font-semibold tracking-wide text-zinc-200 uppercase">
						<ScanText class="h-3.5 w-3.5 text-[#E5484D]" />
						{draftBBox ? 'Bubble Baru (Manual)' : 'Inspector Bubble'}
					</h3>
					<span class="font-mono text-[11px] text-zinc-500">{regions.length} region</span>
				</div>

				{#if draftBBox}
					<div class="space-y-3">
						<div class="flex items-center justify-between rounded-lg border border-[#E5484D]/30 bg-[#E5484D]/10 px-2.5 py-1.5 font-mono text-[11px] text-rose-200">
							<span>X:{draftBBox.x} Y:{draftBBox.y} — {draftBBox.width}x{draftBBox.height}px</span>
							<button
								type="button"
								onclick={() => (draftBBox = null)}
								class="text-[#FF8A8E] hover:text-white"
								title="Batal"
							>
								<X class="h-3.5 w-3.5" />
							</button>
						</div>

						<div>
							<label class="mb-1 block text-[11px] font-medium text-zinc-300" for="new-tl">
								Teks Bubble (Bahasa Indonesia)
							</label>
							<textarea
								id="new-tl"
								rows="3"
								bind:value={draftTl}
								placeholder="Tulis dialog atau SFX baru..."
								class="w-full rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-2.5 py-2 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
							></textarea>
						</div>

						<label class="flex cursor-pointer items-center justify-between rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-2 text-xs text-zinc-300">
							<span>Bersihkan latar (Flat / LaMa ONNX)</span>
							<input
								type="checkbox"
								bind:checked={draftCleanBg}
								class="h-4 w-4 rounded border-white/[0.12] bg-[#131317] accent-[#E5484D]"
							/>
						</label>

						<div>
							<span class="mb-1 block text-[11px] text-zinc-400">Style Font (CC Wild Words)</span>
							<div class="grid grid-cols-3 gap-1 rounded-md border border-white/[0.08] bg-[#0B0B0D] p-0.5 text-[11px]">
								{#each [
									['roman', 'Normal'],
									['italic', 'Italic'],
									['bold_italic', 'Bold Italic']
								] as [val, label]}
									<button
										type="button"
										onclick={() => (draftStyle = val as FontStyle)}
										class="rounded py-1 font-medium transition {draftStyle === val
											? 'bg-[#E5484D] text-white'
											: 'text-zinc-400 hover:text-white'}"
									>
										{label}
									</button>
								{/each}
							</div>
						</div>

						<div class="grid grid-cols-3 gap-2">
							<div>
								<span class="mb-1 block text-[11px] text-zinc-400">Font (px)</span>
								<input
									type="number"
									min="8"
									max="96"
									bind:value={draftFs}
									class="w-full rounded-md border border-white/[0.08] bg-[#0B0B0D] px-2 py-1.5 font-mono text-xs text-zinc-200 outline-none focus:border-[#E5484D]"
								/>
							</div>
							<div>
								<span class="mb-1 block text-[11px] text-zinc-400">Spasi</span>
								<input
									type="number"
									step="0.01"
									min="0"
									max="1"
									bind:value={draftLs}
									class="w-full rounded-md border border-white/[0.08] bg-[#0B0B0D] px-2 py-1.5 font-mono text-xs text-zinc-200 outline-none focus:border-[#E5484D]"
								/>
							</div>
							<div>
								<span class="mb-1 block text-[11px] text-zinc-400">Perataan</span>
								<div class="grid grid-cols-3 rounded-md border border-white/[0.08] bg-[#0B0B0D] p-0.5">
									<button
										type="button"
										onclick={() => (draftAlign = 'left')}
										class="flex justify-center rounded py-1 {draftAlign === 'left' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
									>
										<AlignLeft class="h-3.5 w-3.5" />
									</button>
									<button
										type="button"
										onclick={() => (draftAlign = 'center')}
										class="flex justify-center rounded py-1 {draftAlign === 'center' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
									>
										<AlignCenter class="h-3.5 w-3.5" />
									</button>
									<button
										type="button"
										onclick={() => (draftAlign = 'right')}
										class="flex justify-center rounded py-1 {draftAlign === 'right' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
									>
										<AlignRight class="h-3.5 w-3.5" />
									</button>
								</div>
							</div>
						</div>

						<div class="grid grid-cols-3 gap-2">
							<button
								type="button"
								onclick={() => (draftBBox = null)}
								class="rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-2 py-2 text-xs font-medium text-zinc-300 hover:bg-zinc-800"
							>
								Batal
							</button>
							<button
								type="button"
								disabled={creatingRegion}
								onclick={createManualRegion}
								class="col-span-2 inline-flex items-center justify-center gap-1.5 rounded-lg bg-[#E5484D] px-3 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A] disabled:opacity-50"
							>
								{#if creatingRegion}
									<Loader2 class="h-3.5 w-3.5 animate-spin" />
									Membuat...
								{:else}
									<Plus class="h-3.5 w-3.5" />
									Buat &amp; Render Bubble
								{/if}
							</button>
						</div>
					</div>
				{:else if selectedRegion}
					<div class="space-y-3">
						<div>
							<label class="mb-1 block text-[11px] font-medium text-zinc-400" for="ed-src">
								Teks OCR Asli
							</label>
							<textarea
								id="ed-src"
								rows="2"
								readonly
								value={selectedRegion.source_text || ''}
								class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D]/70 px-2.5 py-1.5 text-xs text-zinc-400 outline-none"
							></textarea>
						</div>

						<div>
							<label class="mb-1 block text-[11px] font-medium text-zinc-300" for="ed-tl">
								Terjemahan Indonesia
							</label>
							<textarea
								id="ed-tl"
								rows="3"
								bind:value={formTl}
								class="w-full rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-2.5 py-2 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
							></textarea>
						</div>

						<div class="grid grid-cols-4 gap-2">
							{#each [
								['X', () => formX, (v: number) => (formX = v)],
								['Y', () => formY, (v: number) => (formY = v)],
								['W', () => formW, (v: number) => (formW = v)],
								['H', () => formH, (v: number) => (formH = v)]
							] as [lbl, getter, setter]}
								<div>
									<span class="mb-1 block font-mono text-[10px] text-zinc-500">{lbl}</span>
									<input
										type="number"
										value={getter()}
										oninput={(e) => {
											setter(Number((e.target as HTMLInputElement).value));
											syncFormBBoxToRegion();
										}}
										class="w-full rounded-md border border-white/[0.08] bg-[#0B0B0D] px-2 py-1 font-mono text-xs text-zinc-200 outline-none focus:border-[#E5484D]"
									/>
								</div>
							{/each}
						</div>

						<div>
							<span class="mb-1 block text-[11px] text-zinc-400">Style Font (CC Wild Words)</span>
							<div class="grid grid-cols-3 gap-1 rounded-md border border-white/[0.08] bg-[#0B0B0D] p-0.5 text-[11px]">
								{#each [
									['roman', 'Normal'],
									['italic', 'Italic'],
									['bold_italic', 'Bold Italic']
								] as [val, label]}
									<button
										type="button"
										onclick={() => (formStyle = val as FontStyle)}
										class="rounded py-1 font-medium transition {formStyle === val
											? 'bg-[#E5484D] text-white'
											: 'text-zinc-400 hover:text-white'}"
									>
										{label}
									</button>
								{/each}
							</div>
						</div>

						<div class="grid grid-cols-3 gap-2">
							<div>
								<span class="mb-1 block text-[11px] text-zinc-400">Font (px)</span>
								<input
									type="number"
									min="8"
									max="96"
									bind:value={formFs}
									class="w-full rounded-md border border-white/[0.08] bg-[#0B0B0D] px-2 py-1.5 font-mono text-xs text-zinc-200 outline-none focus:border-[#E5484D]"
								/>
							</div>
							<div>
								<span class="mb-1 block text-[11px] text-zinc-400">Spasi</span>
								<input
									type="number"
									step="0.01"
									min="0"
									max="1"
									bind:value={formLs}
									class="w-full rounded-md border border-white/[0.08] bg-[#0B0B0D] px-2 py-1.5 font-mono text-xs text-zinc-200 outline-none focus:border-[#E5484D]"
								/>
							</div>
							<div>
								<span class="mb-1 block text-[11px] text-zinc-400">Perataan</span>
								<div class="grid grid-cols-3 rounded-md border border-white/[0.08] bg-[#0B0B0D] p-0.5">
									<button
										type="button"
										onclick={() => (formAlign = 'left')}
										class="flex justify-center rounded py-1 {formAlign === 'left' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
									>
										<AlignLeft class="h-3.5 w-3.5" />
									</button>
									<button
										type="button"
										onclick={() => (formAlign = 'center')}
										class="flex justify-center rounded py-1 {formAlign === 'center' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
									>
										<AlignCenter class="h-3.5 w-3.5" />
									</button>
									<button
										type="button"
										onclick={() => (formAlign = 'right')}
										class="flex justify-center rounded py-1 {formAlign === 'right' ? 'bg-[#E5484D] text-white' : 'text-zinc-400 hover:text-white'}"
									>
										<AlignRight class="h-3.5 w-3.5" />
									</button>
								</div>
							</div>
						</div>

						<div class="flex gap-2">
							<button
								type="button"
								disabled={savingRegion}
								onclick={saveAndRender}
								class="inline-flex flex-1 items-center justify-center gap-2 rounded-lg bg-[#E5484D] px-3 py-2 text-xs font-semibold text-white transition hover:bg-[#F2555A] disabled:opacity-50"
							>
								{#if savingRegion}
									<Loader2 class="h-3.5 w-3.5 animate-spin" />
									Merender...
								{:else}
									<Save class="h-3.5 w-3.5" />
									Simpan &amp; Render
								{/if}
							</button>
							<button
								type="button"
								disabled={deletingRegion}
								onclick={removeSelectedRegion}
								class="inline-flex items-center justify-center gap-1 rounded-lg border px-2.5 py-2 text-xs font-medium transition disabled:opacity-50 {confirmDeleteId ===
								selectedRegion.id
									? 'border-rose-500 bg-rose-600 text-white hover:bg-rose-500'
									: 'border-rose-500/40 bg-rose-500/10 text-rose-300 hover:bg-rose-500/20'}"
								title={confirmDeleteId === selectedRegion.id
									? 'Klik sekali lagi untuk menghapus bubble'
									: 'Hapus bubble'}
							>
								{#if deletingRegion}
									<Loader2 class="h-3.5 w-3.5 animate-spin" />
								{:else}
									<Trash2 class="h-3.5 w-3.5" />
								{/if}
								{confirmDeleteId === selectedRegion.id ? 'Yakin?' : 'Hapus'}
							</button>
						</div>
					</div>
				{:else}
					<p class="rounded-lg border border-dashed border-white/[0.08] px-3 py-4 text-center text-xs text-zinc-500">
						Klik atau geser kotak bubble di gambar, atau tekan <span class="font-medium text-[#FF8A8E]">Tambah Bubble</span> untuk membuat region baru.
					</p>
				{/if}

				{#if regions.length > 0}
					<div class="mt-4 border-t border-white/[0.08] pt-3">
						<div class="mb-2 flex items-center gap-1.5 text-[11px] font-medium text-zinc-400">
							<Layers class="h-3 w-3" />
							Daftar Bubble Halaman Ini
						</div>
						<div class="max-h-44 space-y-1 overflow-y-auto pr-1">
							{#each regions as r, idx (r.id)}
								<button
									type="button"
									onclick={() => selectRegion(r)}
									class="flex w-full items-center justify-between gap-2 rounded-lg border px-2.5 py-1.5 text-left text-xs transition {selectedRegionId === r.id
										? 'border-amber-500/50 bg-amber-500/10 text-zinc-100'
										: 'border-white/[0.08] bg-[#0B0B0D]/70 text-zinc-300 hover:border-white/[0.12]'}"
								>
									<span class="truncate">
										<span class="mr-1.5 font-mono text-[10px] text-zinc-500">#{idx + 1}</span>
										{r.translation || r.source_text || '(kosong)'}
									</span>
									<span class="shrink-0 font-mono text-[10px] text-zinc-500">{r.status}</span>
								</button>
							{/each}
						</div>
					</div>
				{/if}
			</div>

			<!-- Crop Card -->
			<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-4">
				<h3 class="mb-3 flex items-center gap-2 text-xs font-semibold tracking-wide text-zinc-200 uppercase">
					<Crop class="h-3.5 w-3.5 text-[#E5484D]" />
					Crop Halaman
				</h3>
				<div class="grid grid-cols-2 gap-2.5">
					<div>
						<span class="mb-1 block text-[11px] text-zinc-400">Crop Atas (px)</span>
						<input
							type="number"
							min="0"
							bind:value={cropTop}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 font-mono text-xs text-zinc-200 outline-none focus:border-[#E5484D]"
						/>
					</div>
					<div>
						<span class="mb-1 block text-[11px] text-zinc-400">Crop Bawah (px)</span>
						<input
							type="number"
							min="0"
							bind:value={cropBottom}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 font-mono text-xs text-zinc-200 outline-none focus:border-[#E5484D]"
						/>
					</div>
				</div>
				<div class="mt-3 grid grid-cols-2 gap-2">
					<button
						type="button"
						disabled={!currentPage || savingCrop}
						onclick={() => saveCrop(false)}
						class="rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-2.5 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-800 disabled:opacity-40"
					>
						Halaman Ini
					</button>
					<button
						type="button"
						disabled={!currentPage || savingCrop}
						onclick={() => saveCrop(true)}
						class="rounded-lg bg-zinc-800 px-2.5 py-1.5 text-xs font-medium text-white hover:bg-zinc-700 disabled:opacity-40"
					>
						Semua Halaman
					</button>
				</div>
			</div>
		</div>
	</div>
</div>
