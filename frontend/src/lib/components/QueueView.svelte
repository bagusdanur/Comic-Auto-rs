<script lang="ts">
	import {
		UploadCloud,
		FileImage,
		X,
		Plus,
		RefreshCw,
		Play,
		Download,
		PenSquare,
		ChevronsUp,
		ChevronUp,
		ChevronDown,
		Square,
		Trash2,
		Loader2,
		FolderOpen,
		Clock,
		Layers,
		Maximize2,
		BookMarked
	} from 'lucide-svelte';
	import StatusBadge from './StatusBadge.svelte';
	import { apiFetch, formatDuration, formatRelativeTime, type Comic, type Job } from '$lib/api';

	let {
		comics,
		jobs,
		onRefresh,
		onOpenEditor,
		onOpenReader,
		onOpenMergedReader,
		onOpenMemory,
		onOpenCreateComic,
		onNotify
	}: {
		comics: Comic[];
		jobs: Job[];
		onRefresh: () => Promise<void>;
		onOpenEditor: (jobId: string) => void;
		onOpenReader: (job: Job) => void;
		onOpenMergedReader: (ch: { title: string; titleSlug: string; chapter: string }) => void;
		onOpenMemory: (target: { title: string; slug: string; comicId?: string }) => void;
		onOpenCreateComic: () => void;
		onNotify: (msg: string, kind?: 'ok' | 'err') => void;
	} = $props();

	let selectedComicId = $state('');
	let title = $state('');
	let chapter = $state('1');
	let provider = $state('9router');
	let rawMode = $state('original');
	let pipelineMode = $state<'translate' | 'clean_only'>('translate');
	let files = $state<File[]>([]);
	let dragging = $state(false);
	let uploading = $state(false);
	let filter = $state<'all' | 'active' | 'done' | 'failed'>('all');
	let deleteConfirmId = $state<string | null>(null);
	let fileInput: HTMLInputElement | null = $state(null);

	function handleComicChange() {
		const found = comics.find((c) => c.id === selectedComicId);
		if (found) title = found.title;
	}

	function addFiles(list: FileList | null) {
		if (!list) return;
		const incoming = Array.from(list);
		files = [...files, ...incoming];
	}

	function removeFile(idx: number) {
		files = files.filter((_, i) => i !== idx);
	}

	function handleDrop(e: DragEvent) {
		e.preventDefault();
		dragging = false;
		addFiles(e.dataTransfer?.files ?? null);
	}

	async function submitJob() {
		if (!files.length) {
			onNotify('Pilih minimal satu gambar atau file ZIP terlebih dahulu.', 'err');
			return;
		}
		uploading = true;
		try {
			const fd = new FormData();
			for (const f of files) fd.append('files', f, f.name);
			fd.append('title', title.trim() || 'Tanpa Judul');
			fd.append('chapter', chapter.trim() || '1');
			fd.append('provider', provider);
			fd.append('rawMode', rawMode);
			if (pipelineMode === 'clean_only') fd.append('cleanOnly', '1');
			if (selectedComicId) fd.append('comicId', selectedComicId);

			const created = await apiFetch<Job>('/jobs', { method: 'POST', body: fd });
			files = [];
			if (fileInput) fileInput.value = '';
			onNotify(`Job ${created.id.slice(0, 8)} masuk antrean.`);
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal mengunggah job.', 'err');
		} finally {
			uploading = false;
		}
	}

	async function moveJob(id: string, move: 'top' | 'up' | 'down') {
		try {
			await apiFetch(`/jobs/${id}/queue`, {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ move })
			});
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal mengubah urutan.', 'err');
		}
	}

	async function cancelJob(id: string) {
		try {
			await apiFetch(`/jobs/${id}/cancel`, { method: 'POST' });
			onNotify('Job dibatalkan.');
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal membatalkan job.', 'err');
		}
	}

	async function confirmDeleteJob() {
		if (!deleteConfirmId) return;
		const id = deleteConfirmId;
		deleteConfirmId = null;
		try {
			await apiFetch(`/jobs/${id}`, { method: 'DELETE' });
			onNotify('Job berhasil dihapus.');
			await onRefresh();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menghapus job.', 'err');
		}
	}

	let filteredJobs = $derived(
		jobs.filter((j) => {
			if (filter === 'active') return ['PROCESSING', 'QUEUED', 'WAITING_RESOURCE'].includes(j.status);
			if (filter === 'done') return ['COMPLETED', 'REVIEW'].includes(j.status);
			if (filter === 'failed') return ['FAILED', 'CANCELLED'].includes(j.status);
			return true;
		})
	);

	function jobTitle(j: Job): string {
		return j.options?.comic_title || j.options?.title || 'Tanpa Judul';
	}
	function jobSlug(j: Job): string {
		return (
			j.options?.title_slug ||
			jobTitle(j)
				.toLowerCase()
				.replace(/[^a-z0-9]+/g, '-')
				.replace(/^-|-$/g, '') ||
			'komik'
		);
	}
	function jobChapter(j: Job): string {
		return String(j.options?.chapter || j.options?.chapter_number || '1');
	}

	let chapterCompletedCounts = $derived.by(() => {
		const counts = new Map<string, number>();
		for (const j of jobs) {
			if (j.status === 'COMPLETED' || j.status === 'REVIEW') {
				const k = `${jobSlug(j)}::${jobChapter(j)}`;
				counts.set(k, (counts.get(k) ?? 0) + 1);
			}
		}
		return counts;
	});
</script>

<div class="grid grid-cols-1 gap-6 xl:grid-cols-12">
	<!-- Upload Card -->
	<div class="xl:col-span-4">
		<div class="sticky top-6 rounded-xl border border-white/[0.08] bg-[#131317]/75 p-5 shadow-sm">
			<div class="mb-4 flex items-center justify-between">
				<div>
					<h2 class="text-sm font-semibold text-zinc-100">Upload Chapter Baru</h2>
					<p class="text-xs text-zinc-400">PNG, JPEG, WebP, AVIF, atau ZIP chapter</p>
				</div>
				<div class="flex h-8 w-8 items-center justify-center rounded-lg bg-[#E5484D]/14 text-[#E5484D]">
					<UploadCloud class="h-4 w-4" />
				</div>
			</div>

			<div class="space-y-3.5">
				<div>
					<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="comic-select">
						Folder Komik
					</label>
					<div class="flex gap-2">
						<select
							id="comic-select"
							bind:value={selectedComicId}
							onchange={handleComicChange}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none transition focus:border-[#E5484D]"
						>
							<option value="">Tanpa folder komik</option>
							{#each comics as c}
								<option value={c.id}>{c.title}</option>
							{/each}
						</select>
						<button
							type="button"
							onclick={onOpenCreateComic}
							class="inline-flex shrink-0 items-center gap-1 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-2 text-xs font-medium text-zinc-300 transition hover:border-white/[0.12] hover:text-white"
							title="Buat folder komik baru"
						>
							<Plus class="h-3.5 w-3.5" />
							Baru
						</button>
					</div>
				</div>

				<div>
					<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="job-title">
						Judul Komik
					</label>
					<input
						id="job-title"
						bind:value={title}
						placeholder="Contoh: The Devil and the Ice Witch"
						class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 outline-none transition focus:border-[#E5484D]"
					/>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="job-ch">
							Chapter
						</label>
						<input
							id="job-ch"
							bind:value={chapter}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none transition focus:border-[#E5484D]"
						/>
					</div>
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="job-prov">
							Provider LLM
						</label>
						<select
							id="job-prov"
							bind:value={provider}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none transition focus:border-[#E5484D]"
						>
							<option value="9router">9Router</option>
							<option value="deepseek">DeepSeek</option>
							<option value="gemini">Gemini</option>
							<option value="openai-compatible">OpenAI-Compatible</option>
						</select>
					</div>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="job-raw">
							Mode Input
						</label>
						<select
							id="job-raw"
							bind:value={rawMode}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none transition focus:border-[#E5484D]"
						>
							<option value="original">Original (Per Halaman)</option>
							<option value="joined">Joined Lossless</option>
						</select>
					</div>
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="job-pipe">
							Pipeline
						</label>
						<select
							id="job-pipe"
							bind:value={pipelineMode}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none transition focus:border-[#E5484D]"
						>
							<option value="translate">OCR + Translate + Typeset</option>
							<option value="clean_only">Clean Only + Logo</option>
						</select>
					</div>
				</div>

				<!-- Dropzone -->
				<div
					role="button"
					tabindex="0"
					ondragenter={(e) => {
						e.preventDefault();
						dragging = true;
					}}
					ondragover={(e) => {
						e.preventDefault();
						dragging = true;
					}}
					ondragleave={() => (dragging = false)}
					ondrop={handleDrop}
					onclick={() => fileInput?.click()}
					onkeydown={(e) => e.key === 'Enter' && fileInput?.click()}
					class="group flex cursor-pointer flex-col items-center justify-center rounded-xl border border-dashed px-4 py-6 text-center transition {dragging
						? 'border-indigo-400 bg-[#E5484D]/10'
						: 'border-white/[0.12]/90 bg-[#0B0B0D]/70 hover:border-[#E5484D]/60 hover:bg-[#0B0B0D]'}"
				>
					<UploadCloud class="mb-2 h-6 w-6 text-zinc-400 transition group-hover:text-[#E5484D]" />
					<p class="text-xs font-medium text-zinc-200">Klik atau tarik file chapter ke sini</p>
					<p class="mt-0.5 text-[11px] text-zinc-500">Mendukung banyak gambar atau 1 file .zip</p>
					<input
						bind:this={fileInput}
						type="file"
						multiple
						accept=".png,.jpg,.jpeg,.webp,.avif,.zip"
						class="hidden"
						onchange={(e) => addFiles((e.target as HTMLInputElement).files)}
					/>
				</div>

				{#if files.length > 0}
					<div class="max-h-36 space-y-1.5 overflow-y-auto rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-2">
						<div class="flex items-center justify-between px-1 text-[11px] text-zinc-400">
							<span>{files.length} file siap diunggah</span>
							<button
								type="button"
								onclick={() => (files = [])}
								class="text-zinc-500 hover:text-rose-400"
							>
								Hapus semua
							</button>
						</div>
						{#each files as f, i}
							<div class="flex items-center justify-between gap-2 rounded-md bg-[#131317] px-2 py-1 text-xs">
								<div class="flex min-w-0 items-center gap-2">
									<FileImage class="h-3.5 w-3.5 shrink-0 text-[#E5484D]" />
									<span class="truncate text-zinc-200">{f.name}</span>
								</div>
								<button
									type="button"
									onclick={() => removeFile(i)}
									class="text-zinc-500 hover:text-zinc-200"
								>
									<X class="h-3.5 w-3.5" />
								</button>
							</div>
						{/each}
					</div>
				{/if}

				<button
					type="button"
					disabled={uploading || files.length === 0}
					onclick={submitJob}
					class="inline-flex w-full items-center justify-center gap-2 rounded-lg bg-[#E5484D] px-4 py-2.5 text-xs font-semibold text-white shadow-sm transition hover:bg-[#F2555A] disabled:cursor-not-allowed disabled:opacity-45"
				>
					{#if uploading}
						<Loader2 class="h-4 w-4 animate-spin" />
						Mengunggah...
					{:else}
						<Play class="h-3.5 w-3.5 fill-current" />
						Masukkan ke Antrean
					{/if}
				</button>
			</div>
		</div>
	</div>

	<!-- Job Queue Feed -->
	<div class="xl:col-span-8">
		<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-5">
			<div class="mb-4 flex flex-wrap items-center justify-between gap-3">
				<div>
					<h2 class="text-sm font-semibold text-zinc-100">Antrean &amp; Riwayat Job</h2>
					<p class="text-xs text-zinc-400">Menampilkan {filteredJobs.length} dari {jobs.length} job terbaru</p>
				</div>
				<div class="flex items-center gap-2">
					<div class="inline-flex rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-0.5 text-xs">
						{#each [
							['all', 'Semua'],
							['active', 'Aktif'],
							['done', 'Selesai'],
							['failed', 'Gagal']
						] as [key, label]}
							<button
								type="button"
								onclick={() => (filter = key as typeof filter)}
								class="rounded-md px-2.5 py-1 font-medium transition {filter === key
									? 'bg-zinc-800 text-white'
									: 'text-zinc-400 hover:text-zinc-200'}"
							>
								{label}
							</button>
						{/each}
					</div>
					<button
						type="button"
						onclick={onRefresh}
						class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 text-xs font-medium text-zinc-300 transition hover:border-white/[0.12] hover:text-white"
					>
						<RefreshCw class="h-3.5 w-3.5" />
						Muat Ulang
					</button>
				</div>
			</div>

			{#if filteredJobs.length === 0}
				<div class="flex flex-col items-center justify-center rounded-xl border border-dashed border-white/[0.08] py-14 text-center">
					<FolderOpen class="mb-2.5 h-8 w-8 text-zinc-600" />
					<p class="text-sm font-medium text-zinc-300">Belum ada job pada filter ini</p>
					<p class="mt-1 text-xs text-zinc-500">Unggah gambar atau ZIP chapter melalui panel sebelah kiri.</p>
				</div>
			{:else}
				<div class="space-y-3">
					{#each filteredJobs as job (job.id)}
						{@const pct = Math.round((job.progress || 0) * 100)}
						{@const waiting = job.status === 'QUEUED' || job.status === 'WAITING_RESOURCE'}
						{@const done = job.status === 'COMPLETED' || job.status === 'REVIEW'}
						<div class="rounded-xl border border-white/[0.08] bg-[#0B0B0D]/80 p-4 transition hover:border-white/[0.12]/90">
							<div class="flex flex-wrap items-start justify-between gap-3">
								<div class="min-w-0 flex-1">
									<div class="flex flex-wrap items-center gap-2">
										<span class="truncate text-sm font-semibold text-zinc-100">
											{job.options?.comic_title || 'Tanpa Judul'}
										</span>
										<span class="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-300">
											Ch. {job.options?.chapter || '1'}
										</span>
										<span class="font-mono text-[11px] text-zinc-500">{job.id.slice(0, 8)}</span>
									</div>
									<div class="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-zinc-400">
										<span class="inline-flex items-center gap-1">
											<Layers class="h-3 w-3 text-zinc-500" />
											{job.options?.original_filename || 'chapter'}
										</span>
										<span>Stage: <strong class="font-medium text-zinc-200">{job.stage}</strong></span>
										<span>Provider: <strong class="font-medium text-zinc-200">{job.options?.provider || '9router'}</strong></span>
										<span class="inline-flex items-center gap-1">
											<Clock class="h-3 w-3 text-zinc-500" />
											{formatRelativeTime(job.created_at)}
											{#if job.completed_at && job.started_at}
												({formatDuration(job.started_at, job.completed_at)})
											{/if}
										</span>
									</div>
								</div>
								<StatusBadge status={job.status} />
							</div>

							<!-- Progress bar -->
							<div class="mt-3 flex items-center gap-2.5">
								<div class="h-1.5 flex-1 overflow-hidden rounded-full bg-zinc-800">
									<div
										class="h-full rounded-full transition-all duration-300 {job.status === 'FAILED'
											? 'bg-rose-500'
											: job.status === 'COMPLETED'
												? 'bg-emerald-500'
												: 'bg-[#E5484D]'}"
										style="width: {pct}%"
									></div>
								</div>
								<span class="w-9 text-right font-mono text-[11px] text-zinc-400">{pct}%</span>
							</div>

							{#if job.error}
								<div class="mt-3 max-h-24 overflow-auto rounded-lg border border-rose-500/25 bg-rose-500/10 p-2.5 font-mono text-[11px] text-rose-300">
									{job.error}
								</div>
							{/if}

							<div class="mt-3 flex flex-wrap items-center gap-2">
								{#if done}
									{@const chKey = `${jobSlug(job)}::${jobChapter(job)}`}
									{@const batchCount = chapterCompletedCounts.get(chKey) ?? 1}
									{#if batchCount > 1}
										<button
											type="button"
											onclick={() =>
												onOpenMergedReader({
													title: jobTitle(job),
													titleSlug: jobSlug(job),
													chapter: jobChapter(job)
												})}
											class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-3 py-1.5 text-xs font-semibold text-white transition hover:bg-[#F2555A]"
											title="Gabungkan semua {batchCount} batch untuk Ch. {jobChapter(job)} jadi 1 Webtoon utuh"
										>
											<Maximize2 class="h-3.5 w-3.5" />
											Baca Full Ch. {jobChapter(job)}
										</button>
										<a
											href="/api/chapters/merged/download?title_slug={encodeURIComponent(jobSlug(job))}&chapter={encodeURIComponent(jobChapter(job))}"
											class="inline-flex items-center gap-1.5 rounded-lg border border-[#E5484D]/40 bg-[#E5484D]/14 px-3 py-1.5 text-xs font-medium text-rose-200 transition hover:bg-[#F2555A]/25 hover:text-white"
											title="Download 1 ZIP gabungan seluruh chapter"
										>
											<Download class="h-3.5 w-3.5" />
											Full ZIP
										</a>
									{:else}
										<button
											type="button"
											onclick={() => onOpenReader(job)}
											class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-3 py-1.5 text-xs font-semibold text-white transition hover:bg-[#F2555A]"
										>
											<Maximize2 class="h-3.5 w-3.5" />
											Baca Webtoon
										</button>
									{/if}
									<button
										type="button"
										onclick={() => onOpenEditor(job.id)}
										class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.12] bg-[#131317] px-3 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-[#E5484D]/50 hover:text-white"
									>
										<PenSquare class="h-3.5 w-3.5 text-[#E5484D]" />
										Editor Bubble
									</button>
									<button
										type="button"
										onclick={() =>
											onOpenMemory({
												title: jobTitle(job),
												slug: jobSlug(job)
											})}
										class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs font-medium text-zinc-300 transition hover:border-[#E5484D]/40 hover:text-white"
										title="Atur Glossary & Relasi Kakak/Adik untuk komik ini"
									>
										<BookMarked class="h-3.5 w-3.5 text-[#E5484D]" />
										Memory
									</button>
									<a
										href="/api/jobs/{job.id}/download"
										class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs font-medium text-zinc-300 transition hover:border-white/[0.12] hover:text-white"
									>
										<Download class="h-3.5 w-3.5" />
										{batchCount > 1 ? 'Batch ZIP' : 'ZIP'}
									</a>
								{/if}

								{#if waiting}
									<button
										type="button"
										onclick={() => moveJob(job.id, 'top')}
										class="inline-flex items-center gap-1 rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs text-zinc-300 hover:border-white/[0.12] hover:text-white"
										title="Pindah paling atas"
									>
										<ChevronsUp class="h-3.5 w-3.5" />
										Top
									</button>
									<button
										type="button"
										onclick={() => moveJob(job.id, 'up')}
										class="inline-flex items-center rounded-lg border border-white/[0.08] bg-[#131317] p-1.5 text-zinc-300 hover:border-white/[0.12] hover:text-white"
										title="Naikkan urutan"
									>
										<ChevronUp class="h-3.5 w-3.5" />
									</button>
									<button
										type="button"
										onclick={() => moveJob(job.id, 'down')}
										class="inline-flex items-center rounded-lg border border-white/[0.08] bg-[#131317] p-1.5 text-zinc-300 hover:border-white/[0.12] hover:text-white"
										title="Turunkan urutan"
									>
										<ChevronDown class="h-3.5 w-3.5" />
									</button>
								{/if}

								{#if waiting || job.status === 'PROCESSING'}
									<button
										type="button"
										onclick={() => cancelJob(job.id)}
										class="inline-flex items-center gap-1.5 rounded-lg border border-rose-500/30 bg-rose-500/10 px-2.5 py-1.5 text-xs font-medium text-rose-300 transition hover:bg-rose-500/20"
									>
										<Square class="h-3 w-3 fill-current" />
										Batalkan
									</button>
								{/if}

								{#if job.status !== 'PROCESSING'}
									<button
										type="button"
										onclick={() => (deleteConfirmId = job.id)}
										class="ml-auto inline-flex items-center gap-1 rounded-lg border border-white/[0.08] px-2.5 py-1.5 text-xs text-zinc-400 transition hover:border-rose-500/40 hover:bg-rose-500/10 hover:text-rose-300"
									>
										<Trash2 class="h-3.5 w-3.5" />
										Hapus
									</button>
								{/if}
							</div>
						</div>
					{/each}
				</div>
			{/if}
		</div>
	</div>
</div>

<!-- Delete Confirmation Modal -->
{#if deleteConfirmId}
	<div class="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-xs">
		<div class="w-full max-w-sm rounded-xl border border-white/[0.08] bg-[#131317] p-5 shadow-2xl">
			<h3 class="text-sm font-semibold text-zinc-100">Hapus Job Permanen?</h3>
			<p class="mt-1.5 text-xs text-zinc-400">
				Seluruh gambar hasil render, metadata, dan arsip ZIP dari job
				<span class="font-mono text-zinc-200">{deleteConfirmId.slice(0, 8)}</span> akan dihapus dari disk.
			</p>
			<div class="mt-5 flex justify-end gap-2">
				<button
					type="button"
					onclick={() => (deleteConfirmId = null)}
					class="rounded-lg border border-white/[0.12] px-3 py-1.5 text-xs font-medium text-zinc-300 hover:bg-zinc-800"
				>
					Batal
				</button>
				<button
					type="button"
					onclick={confirmDeleteJob}
					class="rounded-lg bg-rose-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-rose-500"
				>
					Hapus Permanen
				</button>
			</div>
		</div>
	</div>
{/if}
