export interface SystemStatus {
	cpu: { cores: number; loadAverage: [number, number, number] };
	memory: { total: number; available: number; processRssMb: number };
	disk?: { jobsBytes: number; reclaimableBytes: number; availableBytes: number };
	models: {
		ocrReady: boolean;
		koOcrReady?: boolean;
		ctdReady?: boolean;
		lamaReady: boolean;
		miganReady?: boolean;
		ocrDetectorMode?: string;
		inpaintBackend?: string;
	};
	worker: { status: 'idle' | 'processing'; job: { id: string; stage: string; heartbeat_at?: number } | null };
	queue: Record<string, number>;
	engine: string;
}

export interface Comic {
	id: string;
	title: string;
	slug: string;
	category: string;
	raw_language?: string;
	created_at: number;
	updated_at: number;
	chapter_count: number;
	job_count: number;
	has_cover?: boolean;
}

export interface Chapter {
	id: string;
	comic_id: string;
	number: string;
	slug: string;
	title?: string;
	title_slug?: string;
	created_at: number;
	updated_at: number;
	job_count: number;
	page_count?: number;
	latest_job_id?: string | null;
	latest_status?: string;
}

export interface JobOptions {
	comic_title?: string;
	title_slug?: string;
	chapter?: string;
	provider?: string;
	source_language?: string;
	raw_input_mode?: string;
	clean_only?: boolean;
	original_filename?: string;
	input_files?: string[];
	comic_id?: string;
	chapter_id?: string;
}

export interface Job {
	id: string;
	status: 'QUEUED' | 'WAITING_RESOURCE' | 'PROCESSING' | 'COMPLETED' | 'REVIEW' | 'FAILED' | 'CANCELLED';
	input_path: string;
	output_path: string;
	options: JobOptions;
	stage: string;
	progress: number;
	review_count: number;
	error: string | null;
	queue_position: number | null;
	created_at: number;
	updated_at: number;
	started_at: number | null;
	completed_at: number | null;
	review_pages?: Array<{ page: number; count: number }>;
}

export interface PageImage {
	id: string;
	job_id: string;
	filename: string;
	width: number | null;
	height: number | null;
	status: string;
	output_path: string | null;
	metadata_path: string | null;
	region_count: number;
	crop_top: number;
	crop_bottom: number;
	crop_updated_at: number;
}

export interface BBox {
	x: number;
	y: number;
	width: number;
	height: number;
}

export interface Region {
	id: string;
	image_id: string;
	source_text: string | null;
	translation: string | null;
	bbox: BBox;
	status: string;
	metadata: {
		font_size?: number;
		editor_font_size?: number;
		editor_line_spacing?: number;
		editor_alignment?: 'left' | 'center' | 'right';
		editor_font_style?: 'roman' | 'italic' | 'bold_italic';
		is_manual?: boolean;
		clean_background?: boolean;
		reason?: string;
		[key: string]: unknown;
	};
}

export interface SettingRow {
	key: string;
	value: string;
	updated_at: number;
}

export async function apiFetch<T>(path: string, init: RequestInit = {}): Promise<T> {
	const res = await fetch(`/api${path}`, {
		...init,
		credentials: 'same-origin'
	});
	const raw = await res.text();
	let parsed: unknown = {};
	try {
		parsed = raw ? JSON.parse(raw) : {};
	} catch {
		parsed = { error: raw || `HTTP ${res.status}` };
	}
	if (!res.ok) {
		const msg =
			typeof parsed === 'object' && parsed !== null && 'error' in parsed
				? String((parsed as { error: unknown }).error)
				: `HTTP ${res.status}`;
		throw new Error(msg);
	}
	return parsed as T;
}

export function formatBytes(bytes: number): string {
	if (!bytes || bytes <= 0) return '0 B';
	const units = ['B', 'KB', 'MB', 'GB'];
	let idx = 0;
	let v = bytes;
	while (v >= 1024 && idx < units.length - 1) {
		v /= 1024;
		idx++;
	}
	return `${v.toFixed(idx === 0 ? 0 : 1)} ${units[idx]}`;
}

export function formatRelativeTime(unixSecs: number | null): string {
	if (!unixSecs) return '-';
	const diff = Math.max(0, Math.floor(Date.now() / 1000 - unixSecs));
	if (diff < 60) return `${diff}d lalu`;
	if (diff < 3600) return `${Math.floor(diff / 60)}m lalu`;
	if (diff < 86400) return `${Math.floor(diff / 3600)}j lalu`;
	return `${Math.floor(diff / 86400)}h lalu`;
}

export function formatDuration(start: number | null, end: number | null): string {
	if (!start || !end || end < start) return '-';
	const secs = Math.round(end - start);
	if (secs < 60) return `${secs} dtk`;
	const m = Math.floor(secs / 60);
	const s = secs % 60;
	return `${m}m ${s}d`;
}
