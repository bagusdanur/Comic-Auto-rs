<script lang="ts">
	import {
		CheckCircle2,
		Loader2,
		Clock,
		AlertTriangle,
		XCircle,
		Ban
	} from 'lucide-svelte';

	let { status }: { status: string } = $props();

	const styles: Record<string, string> = {
		COMPLETED: 'bg-emerald-500/10 text-emerald-400 ring-1 ring-emerald-500/25',
		PROCESSING: 'bg-sky-500/10 text-sky-400 ring-1 ring-sky-500/25',
		QUEUED: 'bg-amber-500/10 text-amber-400 ring-1 ring-amber-500/25',
		WAITING_RESOURCE: 'bg-amber-500/10 text-amber-400 ring-1 ring-amber-500/25',
		REVIEW: 'bg-violet-500/10 text-violet-300 ring-1 ring-violet-500/25',
		FAILED: 'bg-rose-500/10 text-rose-400 ring-1 ring-rose-500/25',
		CANCELLED: 'bg-zinc-500/15 text-zinc-400 ring-1 ring-zinc-500/25'
	};
</script>

<span
	class="inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[11px] font-semibold tracking-wide uppercase {styles[status] ?? styles.CANCELLED}"
>
	{#if status === 'COMPLETED'}
		<CheckCircle2 class="h-3 w-3" />
	{:else if status === 'PROCESSING'}
		<Loader2 class="h-3 w-3 animate-spin" />
	{:else if status === 'QUEUED' || status === 'WAITING_RESOURCE'}
		<Clock class="h-3 w-3" />
	{:else if status === 'REVIEW'}
		<AlertTriangle class="h-3 w-3" />
	{:else if status === 'FAILED'}
		<XCircle class="h-3 w-3" />
	{:else}
		<Ban class="h-3 w-3" />
	{/if}
	{status === 'WAITING_RESOURCE' ? 'WAITING' : status}
</span>
