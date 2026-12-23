<script lang="ts">
	import {
		BookMarked,
		BookOpen,
		History,
		Loader2,
		Plus,
		Save,
		Trash2,
		Users,
		X
	} from 'lucide-svelte';
	import { onMount } from 'svelte';
	import { apiFetch } from '$lib/api';

	export interface CharacterRelation {
		speaker: string;
		target: string;
		relation: string;
		call_as: string;
		self_pronoun: string;
		target_pronoun: string;
		notes: string;
	}

	export interface ChapterMemoryNote {
		chapter: string;
		summary: string;
		updated_at: number;
	}

	export interface ComicMemoryPayload {
		terminology: Record<string, string>;
		aliases: Record<string, string>;
		address_names: Record<string, string>;
		relationships: CharacterRelation[];
		style_notes: string[];
		chapter_summaries: ChapterMemoryNote[];
		pronoun_policy?: {
			locked?: boolean;
			first_person?: string;
			second_person?: string;
			instruction?: string;
		} | null;
	}

	let {
		title,
		slug,
		comicId = '',
		onClose,
		onNotify
	}: {
		title: string;
		slug: string;
		comicId?: string;
		onClose: () => void;
		onNotify: (msg: string, kind?: 'ok' | 'err') => void;
	} = $props();

	let activeSubTab = $state<'relations' | 'glossary' | 'chapters'>('relations');
	let loading = $state(true);
	let saving = $state(false);
	let confirmReset = $state(false);

	async function resetMemory() {
		saving = true;
		confirmReset = false;
		try {
			const payload: ComicMemoryPayload = {
				terminology: {},
				aliases: {},
				address_names: {},
				relationships: [],
				style_notes: [],
				chapter_summaries: [],
				pronoun_policy: rawMemory.pronoun_policy ?? null
			};
			await apiFetch(endpoint, {
				method: 'PUT',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify(payload)
			});
			termRows = [];
			addrRows = [];
			relRows = [];
			styleNotesText = '';
			rawMemory = payload;
			onNotify(`Memory & glossary untuk "${title}" berhasil dikosongkan.`);
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal mereset memory.', 'err');
		} finally {
			saving = false;
		}
	}

	let rawMemory = $state<ComicMemoryPayload>({
		terminology: {},
		aliases: {},
		address_names: {},
		relationships: [],
		style_notes: [],
		chapter_summaries: [],
		pronoun_policy: null
	});

	let termRows = $state<Array<{ src: string; dst: string }>>([]);
	let addrRows = $state<Array<{ src: string; dst: string }>>([]);
	let relRows = $state<CharacterRelation[]>([]);
	let styleNotesText = $state('');

	let endpoint = $derived(comicId ? `/comics/${comicId}/memory` : `/memory/${encodeURIComponent(slug)}`);

	onMount(async () => {
		loading = true;
		try {
			const res = await apiFetch<{ memory?: ComicMemoryPayload; profile?: ComicMemoryPayload }>(endpoint);
			const mem = res.memory ?? res.profile ?? rawMemory;
			rawMemory = mem;
			termRows = Object.entries(mem.terminology ?? {})
				.sort(([a], [b]) => a.localeCompare(b))
				.map(([src, dst]) => ({ src, dst }));
			addrRows = Object.entries(mem.address_names ?? {})
				.sort(([a], [b]) => a.localeCompare(b))
				.map(([src, dst]) => ({ src, dst }));
			relRows = (mem.relationships ?? []).map((r) => ({
				speaker: r.speaker ?? '',
				target: r.target ?? '',
				relation: r.relation ?? '',
				call_as: r.call_as ?? '',
				self_pronoun: r.self_pronoun ?? '',
				target_pronoun: r.target_pronoun ?? '',
				notes: r.notes ?? ''
			}));
			styleNotesText = (mem.style_notes ?? []).join('\n');
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal memuat memory komik.', 'err');
		} finally {
			loading = false;
		}
	});

	function addRelation() {
		relRows = [
			...relRows,
			{
				speaker: '',
				target: '',
				relation: 'kakak laki-laki',
				call_as: 'Kak',
				self_pronoun: 'aku',
				target_pronoun: 'Kakak',
				notes: ''
			}
		];
	}

	function removeRelation(idx: number) {
		relRows = relRows.filter((_, i) => i !== idx);
	}

	function addTerm() {
		termRows = [{ src: '', dst: '' }, ...termRows];
	}

	function removeTerm(idx: number) {
		termRows = termRows.filter((_, i) => i !== idx);
	}

	function addAddressName() {
		addrRows = [{ src: '', dst: '' }, ...addrRows];
	}

	function removeAddressName(idx: number) {
		addrRows = addrRows.filter((_, i) => i !== idx);
	}

	async function saveMemory() {
		saving = true;
		try {
			const terminology: Record<string, string> = {};
			for (const r of termRows) {
				const k = r.src.trim();
				const v = r.dst.trim();
				if (k && v) terminology[k] = v;
			}
			const address_names: Record<string, string> = {};
			for (const r of addrRows) {
				const k = r.src.trim();
				const v = r.dst.trim();
				if (k && v) address_names[k] = v;
			}
			const relationships = relRows
				.map((r) => ({
					speaker: r.speaker.trim() || '*',
					target: r.target.trim(),
					relation: r.relation.trim(),
					call_as: r.call_as.trim(),
					self_pronoun: r.self_pronoun.trim(),
					target_pronoun: r.target_pronoun.trim(),
					notes: r.notes.trim()
				}))
				.filter((r) => r.target && r.call_as);

			const style_notes = styleNotesText
				.split('\n')
				.map((s) => s.trim())
				.filter(Boolean);

			const payload: ComicMemoryPayload = {
				terminology,
				aliases: rawMemory.aliases ?? {},
				address_names,
				relationships,
				style_notes,
				chapter_summaries: rawMemory.chapter_summaries ?? [],
				pronoun_policy: rawMemory.pronoun_policy ?? null
			};

			await apiFetch(endpoint, {
				method: 'PUT',
				headers: { 'Content-Type': 'application/json' },
				body: JSON.stringify(payload)
			});
			onNotify(`Memory & Glossary "${title}" berhasil disimpan (${Object.keys(terminology).length} istilah, ${relationships.length} relasi).`);
			onClose();
		} catch (err) {
			onNotify(err instanceof Error ? err.message : 'Gagal menyimpan memory.', 'err');
		} finally {
			saving = false;
		}
	}
</script>

<div class="fixed inset-0 z-50 flex items-center justify-center bg-black/75 p-4 backdrop-blur-xs">
	<div class="flex max-h-[88vh] w-full max-w-4xl flex-col overflow-hidden rounded-2xl border border-white/[0.08] bg-[#131317] shadow-2xl">
		<!-- Header -->
		<div class="flex items-center justify-between border-b border-white/[0.08] px-5 py-4">
			<div class="min-w-0">
				<div class="flex items-center gap-2">
					<BookMarked class="h-4 w-4 text-[#E5484D]" />
					<h3 class="truncate text-sm font-semibold text-white">Memory &amp; Glossary — {title}</h3>
				</div>
				<p class="mt-0.5 font-mono text-[11px] text-zinc-500">
					slug: {slug} · otomatis dipakai &amp; diperbarui tiap chapter
				</p>
			</div>
			<button
				type="button"
				onclick={onClose}
				class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-1.5 text-zinc-400 hover:text-white"
			>
				<X class="h-4 w-4" />
			</button>
		</div>

		<!-- Sub-navigation Tabs -->
		<div class="flex flex-wrap items-center gap-1.5 border-b border-white/[0.08] bg-[#0B0B0D]/70 px-5 py-2.5 text-xs">
			<button
				type="button"
				onclick={() => (activeSubTab = 'relations')}
				class="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 font-medium transition {activeSubTab === 'relations'
					? 'bg-[#E5484D] text-white'
					: 'text-zinc-400 hover:bg-[#131317] hover:text-zinc-200'}"
			>
				<Users class="h-3.5 w-3.5" />
				Relasi Kakak / Adik ({relRows.length})
			</button>
			<button
				type="button"
				onclick={() => (activeSubTab = 'glossary')}
				class="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 font-medium transition {activeSubTab === 'glossary'
					? 'bg-[#E5484D] text-white'
					: 'text-zinc-400 hover:bg-[#131317] hover:text-zinc-200'}"
			>
				<BookOpen class="h-3.5 w-3.5" />
				Glossary &amp; Panggilan ({termRows.length + addrRows.length})
			</button>
			<button
				type="button"
				onclick={() => (activeSubTab = 'chapters')}
				class="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 font-medium transition {activeSubTab === 'chapters'
					? 'bg-[#E5484D] text-white'
					: 'text-zinc-400 hover:bg-[#131317] hover:text-zinc-200'}"
			>
				<History class="h-3.5 w-3.5" />
				Memory Per Chapter ({rawMemory.chapter_summaries?.length ?? 0})
			</button>
		</div>

		<!-- Body -->
		<div class="flex-1 overflow-y-auto p-5">
			{#if loading}
				<div class="flex items-center justify-center gap-2 py-16 text-xs text-zinc-400">
					<Loader2 class="h-4 w-4 animate-spin text-[#E5484D]" />
					Memuat memory komik...
				</div>
			{:else if activeSubTab === 'relations'}
				<div class="space-y-3">
					<div class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-[#E5484D]/25 bg-[#E5484D]/10 p-3 text-xs text-rose-200">
						<p>
							Kunci arah panggilan antar karakter supaya <strong>Kakak</strong> dan <strong>Adik</strong> tidak pernah tertukar saat translate <span class="font-mono">Brother / Sister / Hyung / Oppa / Noona / Unnie</span>.
						</p>
						<button
							type="button"
							onclick={addRelation}
							class="inline-flex shrink-0 items-center gap-1 rounded-lg bg-[#E5484D] px-3 py-1.5 text-xs font-semibold text-white hover:bg-[#F2555A]"
						>
							<Plus class="h-3.5 w-3.5" />
							Tambah Relasi
						</button>
					</div>

					{#if relRows.length === 0}
						<div class="rounded-xl border border-dashed border-white/[0.08] py-10 text-center text-xs text-zinc-500">
							Belum ada aturan relasi karakter. Klik <strong>Tambah Relasi</strong> untuk mengunci siapa Kakak / Adik / Senior.
						</div>
					{:else}
						<div class="space-y-2.5">
							{#each relRows as rel, idx}
								<div class="rounded-xl border border-white/[0.08] bg-[#0B0B0D]/80 p-3">
									<div class="grid grid-cols-1 gap-2 sm:grid-cols-12">
										<div class="sm:col-span-3">
											<label class="mb-1 block text-[10px] font-medium text-zinc-500 uppercase">Pembicara (Siapa)</label>
											<input
												bind:value={rel.speaker}
												placeholder="* atau nama karakter"
												class="w-full rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
											/>
										</div>
										<div class="sm:col-span-3">
											<label class="mb-1 block text-[10px] font-medium text-zinc-500 uppercase">Lawan Bicara (Target)</label>
											<input
												bind:value={rel.target}
												placeholder="Nama target"
												class="w-full rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
											/>
										</div>
										<div class="sm:col-span-3">
											<label class="mb-1 block text-[10px] font-medium text-zinc-500 uppercase">Relasi</label>
											<input
												bind:value={rel.relation}
												placeholder="kakak laki-laki / adik"
												class="w-full rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
											/>
										</div>
										<div class="sm:col-span-2">
											<label class="mb-1 block text-[10px] font-medium text-zinc-500 uppercase">Panggilan</label>
											<input
												bind:value={rel.call_as}
												placeholder="Kak / Adik / Tuan"
												class="w-full rounded-lg border border-white/[0.08] bg-[#131317] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
											/>
										</div>
										<div class="flex items-end justify-end sm:col-span-1">
											<button
												type="button"
												onclick={() => removeRelation(idx)}
												class="rounded-lg border border-white/[0.08] bg-[#131317] p-1.5 text-zinc-500 hover:border-rose-500/40 hover:text-rose-300"
												title="Hapus relasi"
											>
												<Trash2 class="h-3.5 w-3.5" />
											</button>
										</div>
									</div>

									<div class="mt-2 grid grid-cols-1 gap-2 sm:grid-cols-12">
										<div class="sm:col-span-3">
											<input
												bind:value={rel.self_pronoun}
												placeholder="Kata ganti diri (aku/saya)"
												class="w-full rounded-lg border border-white/[0.08] bg-[#131317]/75 px-2.5 py-1 text-[11px] text-zinc-300 outline-none focus:border-[#E5484D]"
											/>
										</div>
										<div class="sm:col-span-3">
											<input
												bind:value={rel.target_pronoun}
												placeholder="Kata ganti lawan (Kakak/kau)"
												class="w-full rounded-lg border border-white/[0.08] bg-[#131317]/75 px-2.5 py-1 text-[11px] text-zinc-300 outline-none focus:border-[#E5484D]"
											/>
										</div>
										<div class="sm:col-span-6">
											<input
												bind:value={rel.notes}
												placeholder="Catatan tambahan (misal: Jangan tertukar jadi Adik)"
												class="w-full rounded-lg border border-white/[0.08] bg-[#131317]/75 px-2.5 py-1 text-[11px] text-zinc-300 outline-none focus:border-[#E5484D]"
											/>
										</div>
									</div>
								</div>
							{/each}
						</div>
					{/if}
				</div>
			{:else if activeSubTab === 'glossary'}
				<div class="space-y-5">
					<!-- Canonical Address Names -->
					<div>
						<div class="mb-2 flex items-center justify-between">
							<div>
								<h4 class="text-xs font-semibold text-zinc-200">Panggilan Nama Baku (Address Names)</h4>
								<p class="text-[11px] text-zinc-500">Contoh: Docheol → Kak Docheol</p>
							</div>
							<button
								type="button"
								onclick={addAddressName}
								class="inline-flex items-center gap-1 rounded-lg border border-white/[0.12] bg-zinc-800 px-2.5 py-1 text-xs text-zinc-200 hover:bg-zinc-700"
							>
								<Plus class="h-3.5 w-3.5" />
								Tambah Panggilan
							</button>
						</div>
						{#if addrRows.length > 0}
							<div class="space-y-1.5">
								{#each addrRows as r, idx}
									<div class="flex items-center gap-2">
										<input
											bind:value={r.src}
											placeholder="Nama sumber"
											class="w-1/2 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
										/>
										<input
											bind:value={r.dst}
											placeholder="Panggilan Indonesia"
											class="w-1/2 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
										/>
										<button
											type="button"
											onclick={() => removeAddressName(idx)}
											class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-1.5 text-zinc-500 hover:text-rose-300"
										>
											<Trash2 class="h-3.5 w-3.5" />
										</button>
									</div>
								{/each}
							</div>
						{/if}
					</div>

					<!-- Terminology Table -->
					<div>
						<div class="mb-2 flex items-center justify-between">
							<div>
								<h4 class="text-xs font-semibold text-zinc-200">Glossary Istilah, Jurus, Sekte &amp; Nama ({termRows.length})</h4>
								<p class="text-[11px] text-zinc-500">Istilah yang dikunci di sini selalu diprioritaskan di setiap chapter.</p>
							</div>
							<button
								type="button"
								onclick={addTerm}
								class="inline-flex items-center gap-1 rounded-lg bg-[#E5484D] px-2.5 py-1 text-xs font-semibold text-white hover:bg-[#F2555A]"
							>
								<Plus class="h-3.5 w-3.5" />
								Tambah Istilah
							</button>
						</div>
						<div class="space-y-1.5">
							{#each termRows as r, idx}
								<div class="flex items-center gap-2">
									<input
										bind:value={r.src}
										placeholder="Istilah asli (EN/KR/JP)"
										class="w-1/2 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
									/>
									<input
										bind:value={r.dst}
										placeholder="Terjemahan baku Indonesia"
										class="w-1/2 rounded-lg border border-white/[0.08] bg-[#0B0B0D] px-2.5 py-1.5 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
									/>
									<button
										type="button"
										onclick={() => removeTerm(idx)}
										class="rounded-lg border border-white/[0.08] bg-[#0B0B0D] p-1.5 text-zinc-500 hover:text-rose-300"
									>
										<Trash2 class="h-3.5 w-3.5" />
									</button>
								</div>
							{/each}
						</div>
					</div>
				</div>
			{:else}
				<div class="space-y-4">
					<div>
						<label class="mb-1.5 block text-xs font-semibold text-zinc-200" for="style-notes-box">
							Catatan Gaya &amp; Konsistensi Khusus Komik Ini (1 aturan per baris)
						</label>
						<textarea
							id="style-notes-box"
							bind:value={styleNotesText}
							rows="4"
							placeholder="Contoh: Gunakan gaya bahasa murim semi-formal; jangan terjemahkan nama sekte secara berbeda antar chapter."
							class="w-full rounded-xl border border-white/[0.08] bg-[#0B0B0D] p-3 text-xs text-zinc-100 outline-none focus:border-[#E5484D]"
						></textarea>
					</div>

					<div>
						<h4 class="mb-2 text-xs font-semibold text-zinc-200">Ringkasan Kontinuitas Per Chapter (Auto-Learned)</h4>
						{#if !rawMemory.chapter_summaries || rawMemory.chapter_summaries.length === 0}
							<div class="rounded-xl border border-dashed border-white/[0.08] py-8 text-center text-xs text-zinc-500">
								Belum ada ringkasan chapter tersimpan. Otomatis terisi setiap selesai memproses chapter baru.
							</div>
						{:else}
							<div class="space-y-2">
								{#each [...rawMemory.chapter_summaries].reverse() as note}
									<div class="rounded-xl border border-white/[0.08] bg-[#0B0B0D]/80 p-3 text-xs">
										<div class="font-mono text-[11px] font-semibold text-[#E5484D]">Chapter {note.chapter}</div>
										<p class="mt-1 text-zinc-300">{note.summary}</p>
									</div>
								{/each}
							</div>
						{/if}
					</div>
				</div>
			{/if}
		</div>

		<!-- Footer -->
		<div class="flex flex-wrap items-center justify-between gap-2 border-t border-white/[0.08] bg-[#0B0B0D]/80 px-5 py-3">
			<div>
				{#if confirmReset}
					<div class="flex items-center gap-1.5 rounded-lg border border-[#E5484D]/40 bg-[#1F1215] px-2.5 py-1 text-xs">
						<span class="text-rose-200">Kosongkan semua memory?</span>
						<button
							type="button"
							disabled={saving}
							onclick={resetMemory}
							class="rounded bg-[#E5484D] px-2 py-0.5 text-[11px] font-semibold text-white hover:bg-[#F2555A]"
						>
							Ya, Reset
						</button>
						<button
							type="button"
							onclick={() => (confirmReset = false)}
							class="px-1 text-[11px] text-zinc-400 hover:text-white"
						>
							Batal
						</button>
					</div>
				{:else}
					<button
						type="button"
						disabled={saving || loading}
						onclick={() => (confirmReset = true)}
						class="inline-flex items-center gap-1.5 rounded-lg border border-white/[0.08] px-3 py-1.5 text-xs font-medium text-zinc-400 transition hover:border-[#E5484D]/40 hover:text-[#E5484D] disabled:opacity-40"
					>
						<Trash2 class="h-3.5 w-3.5" />
						Reset Memory
					</button>
				{/if}
			</div>

			<div class="flex items-center gap-2">
				<button
					type="button"
					onclick={onClose}
					class="rounded-lg border border-white/[0.12] px-3.5 py-1.5 text-xs font-medium text-zinc-300 hover:bg-zinc-800"
				>
					Batal
				</button>
				<button
					type="button"
					disabled={saving || loading}
					onclick={saveMemory}
					class="inline-flex items-center gap-1.5 rounded-lg bg-[#E5484D] px-4 py-1.5 text-xs font-semibold text-white hover:bg-[#F2555A] disabled:opacity-50"
				>
					{#if saving}
						<Loader2 class="h-3.5 w-3.5 animate-spin" />
						Menyimpan...
					{:else}
						<Save class="h-3.5 w-3.5" />
						Simpan Memory &amp; Glossary
					{/if}
				</button>
			</div>
		</div>
	</div>
</div>
