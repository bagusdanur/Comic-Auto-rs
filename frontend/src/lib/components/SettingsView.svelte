<script lang="ts">
	import {
		Save,
		FlaskConical,
		Cpu,
		MemoryStick,
		HardDrive,
		CheckCircle2,
		XCircle,
		Loader2,
		Power,
		Trash2,
		RefreshCw
	} from 'lucide-svelte';
	import { apiFetch, formatBytes, type SettingRow, type SystemStatus } from '$lib/api';
	import { onMount } from 'svelte';

	let {
		status,
		onRefreshStatus,
		onNotify
	}: {
		status: SystemStatus | null;
		onRefreshStatus: () => Promise<void>;
		onNotify: (msg: string, kind?: 'ok' | 'err') => void;
	} = $props();

	let model = $state('');
	let fallbacks = $state('');
	let ocrDetectorMode = $state('auto');
	let inpaintBackend = $state('auto');
	let visionContextEnabled = $state(true);
	let visionModel = $state('cbai/glm-5.3-flash');
	let minRam = $state(768);
	let pollSecs = $state(3);
	let autoCleanupEnabled = $state(true);
	let autoCleanupDays = $state(7);
	let saving = $state(false);
	let testing = $state(false);
	let unloading = $state(false);
	let cleaning = $state(false);
	let testResult = $state<{ ok: boolean; msg: string } | null>(null);

	onMount(async () => {
		try {
			const rows = await apiFetch<SettingRow[]>('/settings');
			const map = Object.fromEntries(rows.map((r) => [r.key, r.value]));
			model = map.ninerouter_model || '';
			fallbacks = map.ninerouter_fallback_models || '';
			ocrDetectorMode = map.ocr_detector_mode || 'auto';
			inpaintBackend = map.inpaint_backend || 'auto';
			visionContextEnabled = (map.vision_context_enabled ?? 'true').toLowerCase() !== 'false';
			visionModel = map.vision_model || 'cbai/glm-5.3-flash';
			minRam = Number(map.minimum_free_ram_mb || 768);
			pollSecs = Number(map.poll_interval_seconds || 3);
			autoCleanupEnabled = (map.auto_cleanup_enabled ?? 'true').toLowerCase() !== 'false';
			autoCleanupDays = Number(map.auto_cleanup_days || 7);
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memuat pengaturan.', 'err');
		}
	});

	async function saveSettings() {
		saving = true;
		try {
			const body: Record<string, string | number | boolean> = {
				minimum_free_ram_mb: Number(minRam),
				poll_interval_seconds: Number(pollSecs),
				auto_cleanup_enabled: autoCleanupEnabled,
				auto_cleanup_days: Math.max(1, Math.min(365, Math.round(Number(autoCleanupDays || 7)))),
				ocr_detector_mode: ocrDetectorMode,
				inpaint_backend: inpaintBackend,
				vision_context_enabled: visionContextEnabled,
				vision_model: visionModel.trim() || 'cbai/glm-5.3-flash'
			};
			if (model.trim()) body.ninerouter_model = model.trim();
			if (fallbacks.trim()) body.ninerouter_fallback_models = fallbacks.trim();
			await apiFetch('/settings', {
				method: 'PATCH',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify(body)
			});
			onNotify('Pengaturan tersimpan ke database SQLite.');
			await onRefreshStatus();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menyimpan pengaturan.', 'err');
		} finally {
			saving = false;
		}
	}

	async function testTranslator() {
		if (!model.trim()) {
			onNotify('Isi nama model 9Router terlebih dahulu.', 'err');
			return;
		}
		testing = true;
		testResult = null;
		try {
			const r = await apiFetch<{ ok: boolean; model: string }>('/settings/test-translator', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({ model: model.trim() })
			});
			testResult = { ok: true, msg: `Model ${r.model} merespons JSON valid.` };
		} catch (err) {
			testResult = {
				ok: false,
				msg: err instanceof Error ? err.message : 'Koneksi 9Router gagal.'
			};
		} finally {
			testing = false;
		}
	}

	async function unloadModels() {
		unloading = true;
		try {
			const r = await apiFetch<{ process_rss_mb: number }>('/models/unload', { method: 'POST' });
			onNotify(`Sesi ONNX dibebaskan. RSS sekarang ${r.process_rss_mb.toFixed(1)} MB.`);
			await onRefreshStatus();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal melepas sesi ONNX.', 'err');
		} finally {
			unloading = false;
		}
	}

	async function runCleanup() {
		cleaning = true;
		try {
			const r = await apiFetch<{
				files_removed: number;
				bytes_freed: number;
			}>('/system/cleanup', {
				method: 'POST',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify({
					retentionDays: Math.max(1, Math.min(365, Math.round(Number(autoCleanupDays || 7))))
				})
			});
			onNotify(
				`Pembersihan selesai: ${r.files_removed} file dihapus, ${formatBytes(r.bytes_freed)} ruang dihemat.`
			);
			await onRefreshStatus();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal membersihkan cache disk.', 'err');
		} finally {
			cleaning = false;
		}
	}

	let usedRamPct = $derived(
		status && status.memory.total > 0
			? Math.round(((status.memory.total - status.memory.available) / status.memory.total) * 100)
			: 0
	);
</script>

<div class="grid grid-cols-1 gap-6 lg:grid-cols-12">
	<!-- Model & Worker Config -->
	<div class="lg:col-span-6">
		<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-5">
			<h2 class="text-sm font-semibold text-zinc-100">Konfigurasi Translasi &amp; Worker</h2>
			<p class="mt-0.5 text-xs text-zinc-400">
				Disimpan di tabel <span class="font-mono text-zinc-300">settings</span> dan langsung aktif untuk job berikutnya.
			</p>

			<div class="mt-4 space-y-3.5">
				<div>
					<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="set-model">
						Model Utama 9Router
					</label>
					<input
						id="set-model"
						bind:value={model}
						placeholder="cbai/kimi-k2.6 atau cbai/deepseek-v4.1-flash"
						class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
					/>
					<p class="mt-1 text-[11px] text-zinc-500">
						Tip: model non-reasoning seperti <span class="font-mono text-zinc-400">cbai/kimi-k2.6</span> atau
						<span class="font-mono text-zinc-400">cbai/deepseek-v4.1-flash</span> jauh lebih cepat per chapter.
					</p>
				</div>

				<div>
					<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="set-fb">
						Fallback Models (pisah koma)
					</label>
					<input
						id="set-fb"
						bind:value={fallbacks}
						placeholder="cbai/kimi-k2.6,cbai/glm-5.2,cbai/deepseek-v4.1-flash"
						class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
					/>
				</div>

				<div class="grid grid-cols-1 gap-3 sm:grid-cols-2">
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="set-ocr-det">
							Detector Teks OCR
						</label>
						<select
							id="set-ocr-det"
							bind:value={ocrDetectorMode}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						>
							<option value="auto">Auto (PP-OCR Cepat — Rekomendasi CPU)</option>
							<option value="hybrid">Hybrid (PP-OCR + CTD-INT8 Mask &amp; Blok)</option>
							<option value="ctd">CTD Penuh (Font Komik / Stylized)</option>
							<option value="ppocr">PP-OCR DBNet Saja</option>
						</select>
					</div>
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="set-inpaint">
							Engine Inpainting Artwork
						</label>
						<select
							id="set-inpaint"
							bind:value={inpaintBackend}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						>
							<option value="auto">Auto (MI-GAN Cepat CPU)</option>
							<option value="migan">MI-GAN 512 (27 MB, Cepat)</option>
							<option value="lama">LaMa FP32 (197 MB, Berat)</option>
						</select>
					</div>
				</div>

				<div class="rounded-xl border border-white/[0.08] bg-[#0B0B0D]/80 p-3.5">
					<div class="flex items-center justify-between gap-2">
						<div>
							<div class="text-xs font-semibold text-zinc-200">Vision Context Pembicara (Kakak / Adik)</div>
							<p class="mt-0.5 text-[11px] text-zinc-500">
								Hanya aktif di halaman yang memuat kata kekerabatan (Brother/Sister/Hyung/Oppa/Unnie) agar panggilan tidak tertukar.
							</p>
						</div>
						<label class="inline-flex cursor-pointer items-center gap-2 text-xs text-zinc-300">
							<input
								type="checkbox"
								bind:checked={visionContextEnabled}
								class="h-4 w-4 rounded border-white/[0.12] bg-[#131317] accent-[#E5484D]"
							/>
							<span>Aktif</span>
						</label>
					</div>
					<div class="mt-3">
						<label class="mb-1 block text-[11px] font-medium text-zinc-400" for="set-vision-model">
							Model Vision 9Router (harus mendukung input gambar)
						</label>
						<input
							id="set-vision-model"
							bind:value={visionModel}
							disabled={!visionContextEnabled}
							placeholder="cbai/glm-5.3-flash"
							class="w-full rounded-lg border border-white/[0.08] bg-[#131317] px-3 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D] disabled:opacity-45"
						/>
					</div>
				</div>

				<div class="grid grid-cols-2 gap-3">
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="set-ram">
							Minimum RAM Bebas (MB)
						</label>
						<input
							id="set-ram"
							type="number"
							min="256"
							bind:value={minRam}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						/>
					</div>
					<div>
						<label class="mb-1.5 block text-xs font-medium text-zinc-400" for="set-poll">
							Interval Poll Antrean (detik)
						</label>
						<input
							id="set-poll"
							type="number"
							min="1"
							max="30"
							bind:value={pollSecs}
							class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						/>
					</div>
				</div>

				<div class="flex flex-wrap gap-2 pt-2">
					<button
						type="button"
						disabled={saving}
						onclick={saveSettings}
						class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-4 py-2 text-xs font-semibold text-white hover:bg-[#F2555A] disabled:opacity-50"
					>
						{#if saving}
							<Loader2 class="h-3.5 w-3.5 animate-spin" />
						{:else}
							<Save class="h-3.5 w-3.5" />
						{/if}
						Simpan Pengaturan
					</button>
					<button
						type="button"
						disabled={testing}
						onclick={testTranslator}
						class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-4 py-2 text-xs font-medium text-zinc-200 hover:bg-zinc-800 disabled:opacity-50"
					>
						{#if testing}
							<Loader2 class="h-3.5 w-3.5 animate-spin" />
						{:else}
							<FlaskConical class="h-3.5 w-3.5" />
						{/if}
						Tes Model 9Router
					</button>
				</div>

				{#if testResult}
					<div
						class="flex items-start gap-2 rounded-lg border p-3 text-xs {testResult.ok
							? 'border-emerald-500/30 bg-emerald-500/10 text-emerald-300'
							: 'border-rose-500/30 bg-rose-500/10 text-rose-300'}"
					>
						{#if testResult.ok}
							<CheckCircle2 class="mt-0.5 h-4 w-4 shrink-0" />
						{:else}
							<XCircle class="mt-0.5 h-4 w-4 shrink-0" />
						{/if}
						<span>{testResult.msg}</span>
					</div>
				{/if}
			</div>
		</div>
	</div>

	<!-- Host Telemetry, ONNX Control & Storage Cleanup -->
	<div class="space-y-4 lg:col-span-6">
		<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-5">
			<div class="flex items-center justify-between">
				<div>
					<h2 class="text-sm font-semibold text-zinc-100">Runtime Rust &amp; Sesi ONNX</h2>
					<p class="mt-0.5 text-xs text-zinc-400">
						Single binary terpadu: Axum API, SvelteKit UI, CTD + PP-OCR ONNX, MI-GAN + LaMa ONNX.
					</p>
				</div>
				<button
					type="button"
					disabled={unloading}
					onclick={unloadModels}
					class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-3 py-1.5 text-xs font-medium text-zinc-200 hover:border-[#E5484D]/50 hover:text-white disabled:opacity-40"
				>
					<Power class="h-3.5 w-3.5" />
					Unload ONNX
				</button>
			</div>

			{#if status}
				<div class="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-3">
					<div class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-3">
						<div class="flex items-center gap-1.5 text-[11px] text-zinc-400">
							<Cpu class="h-3.5 w-3.5 text-[#E5484D]" />
							CPU ({status.cpu.cores} core)
						</div>
						<div class="mt-1 font-mono text-base font-semibold text-zinc-100">
							{status.cpu.loadAverage[0].toFixed(2)}
						</div>
						<div class="font-mono text-[10px] text-zinc-500">
							5m: {status.cpu.loadAverage[1].toFixed(2)} | 15m: {status.cpu.loadAverage[2].toFixed(2)}
						</div>
					</div>

					<div class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-3">
						<div class="flex items-center gap-1.5 text-[11px] text-zinc-400">
							<MemoryStick class="h-3.5 w-3.5 text-emerald-400" />
							RAM Proses Rust
						</div>
						<div class="mt-1 font-mono text-base font-semibold text-zinc-100">
							{status.memory.processRssMb.toFixed(1)} MB
						</div>
						<div class="text-[10px] text-zinc-500">Auto-unload idle 180 dtk</div>
					</div>

					<div class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-3">
						<div class="flex items-center gap-1.5 text-[11px] text-zinc-400">
							<HardDrive class="h-3.5 w-3.5 text-sky-400" />
							RAM VPS Tersedia
						</div>
						<div class="mt-1 font-mono text-base font-semibold text-zinc-100">
							{formatBytes(status.memory.available)}
						</div>
						<div class="mt-1 h-1.5 overflow-hidden rounded-full bg-zinc-800">
							<div class="h-full bg-sky-500" style="width: {usedRamPct}%"></div>
						</div>
					</div>
				</div>

				<div class="mt-4 grid grid-cols-1 gap-2.5 sm:grid-cols-2">
					<div class="flex items-center justify-between rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2.5 text-xs">
						<span class="text-zinc-300">Comic Text Detector (CTD)</span>
						<span class="inline-flex items-center gap-1 font-medium {status.models.ctdReady ? 'text-emerald-400' : 'text-amber-400'}">
							{#if status.models.ctdReady}
								<CheckCircle2 class="h-3.5 w-3.5" /> Siap
							{:else}
								<XCircle class="h-3.5 w-3.5" /> Fallback
							{/if}
						</span>
					</div>
					<div class="flex items-center justify-between rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2.5 text-xs">
						<span class="text-zinc-300">PP-OCRv5 Multi (EN/JP/ZH)</span>
						<span class="inline-flex items-center gap-1 font-medium {status.models.ocrReady ? 'text-emerald-400' : 'text-rose-400'}">
							{#if status.models.ocrReady}
								<CheckCircle2 class="h-3.5 w-3.5" /> Siap
							{:else}
								<XCircle class="h-3.5 w-3.5" /> Tidak Ada
							{/if}
						</span>
					</div>
					<div class="flex items-center justify-between rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2.5 text-xs">
						<span class="text-zinc-300">PP-OCRv5 Korean (Hangul)</span>
						<span class="inline-flex items-center gap-1 font-medium {status.models.koOcrReady ? 'text-emerald-400' : 'text-amber-400'}">
							{#if status.models.koOcrReady}
								<CheckCircle2 class="h-3.5 w-3.5" /> Siap
							{:else}
								<XCircle class="h-3.5 w-3.5" /> Belum Ada
							{/if}
						</span>
					</div>
					<div class="flex items-center justify-between rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2.5 text-xs">
						<span class="text-zinc-300">MI-GAN 512 ONNX (Cepat)</span>
						<span class="inline-flex items-center gap-1 font-medium {status.models.miganReady ? 'text-emerald-400' : 'text-amber-400'}">
							{#if status.models.miganReady}
								<CheckCircle2 class="h-3.5 w-3.5" /> Siap
							{:else}
								<XCircle class="h-3.5 w-3.5" /> Fallback
							{/if}
						</span>
					</div>
					<div class="flex items-center justify-between rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2.5 text-xs">
						<span class="text-zinc-300">LaMa ONNX (Heavy)</span>
						<span class="inline-flex items-center gap-1 font-medium {status.models.lamaReady ? 'text-emerald-400' : 'text-amber-400'}">
							{#if status.models.lamaReady}
								<CheckCircle2 class="h-3.5 w-3.5" /> Siap
							{:else}
								<XCircle class="h-3.5 w-3.5" /> Fallback
							{/if}
						</span>
					</div>
				</div>
			{/if}
		</div>

		<!-- Storage & Auto-Cleanup Disk Card -->
		<div class="rounded-xl border border-white/[0.08] bg-[#131317]/75 p-5">
			<div class="flex items-center justify-between gap-3">
				<div>
					<h2 class="flex items-center gap-2 text-sm font-semibold text-zinc-100">
						<HardDrive class="h-4 w-4 text-[#E5484D]" />
						Penyimpanan &amp; Auto-Cleanup Disk
					</h2>
					<p class="mt-0.5 text-xs text-zinc-400">
						Membersihkan cache sementara tanpa menghapus hasil terjemahan, ZIP, atau file original.
					</p>
				</div>
				<button
					type="button"
					onclick={() => onRefreshStatus()}
					class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-1.5 text-zinc-400 hover:text-white"
					title="Muat ulang status disk"
				>
					<RefreshCw class="h-3.5 w-3.5" />
				</button>
			</div>

			{#if status?.disk}
				<div class="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-3">
					<div class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-3">
						<div class="text-[11px] text-zinc-400">Ukuran Folder Jobs</div>
						<div class="mt-1 font-mono text-base font-semibold text-zinc-100">
							{formatBytes(status.disk.jobsBytes)}
						</div>
					</div>
					<div class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-3">
						<div class="text-[11px] text-zinc-400">Cache Bisa Dihemat</div>
						<div class="mt-1 font-mono text-base font-semibold text-amber-300">
							{formatBytes(status.disk.reclaimableBytes)}
						</div>
					</div>
					<div class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-3">
						<div class="text-[11px] text-zinc-400">Sisa Disk VPS</div>
						<div class="mt-1 font-mono text-base font-semibold text-emerald-400">
							{formatBytes(status.disk.availableBytes)}
						</div>
					</div>
				</div>
			{/if}

			<div class="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-2 sm:items-end">
				<label class="flex cursor-pointer items-center justify-between rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-2 text-xs text-zinc-200">
					<span>Auto-cleanup berkala (tiap 6 jam)</span>
					<input
						type="checkbox"
						bind:checked={autoCleanupEnabled}
						class="h-4 w-4 rounded border-white/[0.12] bg-[#131317] accent-[#E5484D]"
					/>
				</label>
				<div>
					<label class="mb-1 block text-[11px] font-medium text-zinc-400" for="set-retention">
						Retensi Cache cleaned.png (hari)
					</label>
					<input
						id="set-retention"
						type="number"
						min="1"
						max="365"
						bind:value={autoCleanupDays}
						class="w-full rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-3 py-1.5 font-mono text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
					/>
				</div>
			</div>

			<div class="mt-3 flex flex-wrap gap-2">
				<button
					type="button"
					disabled={saving}
					onclick={saveSettings}
					class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.12] bg-[#0B0B0D] px-3 py-2 text-xs font-medium text-zinc-200 hover:bg-zinc-800 disabled:opacity-50"
				>
					<Save class="h-3.5 w-3.5" />
					Simpan Jadwal
				</button>
				<button
					type="button"
					disabled={cleaning}
					onclick={runCleanup}
					class="inline-flex items-center gap-1.5 rounded-lg bg-amber-600 px-3.5 py-2 text-xs font-semibold text-white hover:bg-amber-500 disabled:opacity-50"
				>
					{#if cleaning}
						<Loader2 class="h-3.5 w-3.5 animate-spin" />
						Membersihkan...
					{:else}
						<Trash2 class="h-3.5 w-3.5" />
						Bersihkan Cache Sekarang
					{/if}
				</button>
			</div>
		</div>
	</div>
</div>
