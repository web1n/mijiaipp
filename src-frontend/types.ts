export type ActivePage = 'printers' | 'jobs';

export interface DeviceRow {
	key: string;
	backend: string;
	name: string;
	ipp_path: string | null;
	address: string | null;
	online: boolean;
	verified: boolean;
	state: string | null;
	firmware: string | null;
	serial_number: string | null;
	battery: number | null;
}

export interface JobRow {
	id: number;
	name: string;
	printer: string | null;
	state: string;
	pages: number | null;
	progress: number | null;
	stage: string | null;
	reason: string;
	detail: string | null;
}

export interface DiscoverySnapshot {
	ready: boolean;
	error: string | null;
	devices: DeviceRow[];
	jobs: JobRow[];
}

export interface DeviceHint {
	tone: 'neutral' | 'warning' | 'error';
	text: string;
}
