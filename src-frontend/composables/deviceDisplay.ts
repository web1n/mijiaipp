import type { DeviceHint, DeviceRow, JobRow } from '../types';

const jobLabels: Record<string, string> = {
	Pending: '排队中',
	Held: '等待文档',
	Processing: '打印中',
	Canceled: '已取消',
	Aborted: '失败',
	Completed: '已完成',
};

const jobStageLabels: Record<string, string> = {
	preparing: '准备中',
	rendering: '渲染中',
	connecting: '连接中',
	checking: '检查中',
	transferring: '传输中',
	waiting: '等待中',
	printing: '打印中',
};

const jobStageReasons: Record<string, string> = {
	preparing: '正在解析文档',
	rendering: '正在渲染图片',
	connecting: '正在连接打印机',
	checking: '正在获取打印机状态',
	transferring: '正在传输数据',
	waiting: '等待打印机处理',
	printing: '打印机正在打印',
};

const jobReasonLabels: Record<string, string> = {
	none: '—',
	'job-data-insufficient': '等待接收文档',
	'job-printing': '正在打印',
	'job-completed-successfully': '打印完成',
	'job-canceled-by-user': '用户已取消',
	'document-format-error': '文档格式错误',
	'aborted-by-system': '系统中止',
};

const backendPrinterLabels: Record<string, string> = {
	mijia: '米家打印机',
	virtual: '虚拟打印机',
};

export function backendPrinterLabel(backend: string): string {
	return backendPrinterLabels[backend] ?? backend;
}

export function deviceStatusLabel(device: DeviceRow): string {
	if (!device.online) return '离线';
	if (!device.verified) return '等待验证';
	if (device.state === 'MediaEmpty') return '缺纸';
	if (device.state === 'DeviceError') return '设备异常';
	if (device.state === 'Processing') return '打印中';
	return '在线';
}

export function deviceStatusType(
	device: DeviceRow,
): 'default' | 'info' | 'success' | 'warning' | 'error' {
	const status = deviceStatusLabel(device);
	if (status === '在线') return 'success';
	if (status === '缺纸') return 'warning';
	if (status === '设备异常') return 'error';
	if (status === '打印中') return 'info';
	return 'default';
}

export function statusDotClass(device: DeviceRow): string {
	const status = deviceStatusLabel(device);
	if (status === '在线') return 'bg-emerald-500';
	if (status === '缺纸') return 'bg-amber-500';
	if (status === '设备异常') return 'bg-red-500';
	if (status === '打印中') return 'bg-blue-500';
	return 'bg-neutral-300';
}

export function statusTextClass(device: DeviceRow): string {
	const status = deviceStatusLabel(device);
	if (status === '在线') return 'text-emerald-600';
	if (status === '缺纸') return 'text-amber-600';
	if (status === '设备异常') return 'text-red-600';
	if (status === '打印中') return 'text-blue-600';
	return 'text-neutral-400';
}

export function batteryBarClass(level: number): string {
	if (level <= 15) return 'bg-red-500';
	if (level <= 30) return 'bg-amber-500';
	return 'bg-emerald-500';
}

export function deviceSubtitle(device: DeviceRow): string {
	const parts: string[] = [backendPrinterLabel(device.backend)];
	if (device.battery !== null) {
		parts.push(`电量 ${device.battery}%`);
	}
	return parts.join(' · ');
}

export function deviceHint(device: DeviceRow): DeviceHint | null {
	if (!device.online) {
		return {
			tone: 'neutral',
			text: '设备当前处于离线或休眠状态，唤醒后点击「刷新设备」即可重新连接',
		};
	}
	if (!device.verified) {
		return { tone: 'neutral', text: '正在验证打印机状态与能力，请稍候' };
	}
	if (device.state === 'MediaEmpty') {
		return { tone: 'warning', text: '检测到相纸已用完，装入相纸后可继续打印' };
	}
	if (device.state === 'DeviceError') {
		return { tone: 'error', text: '打印机报告设备异常，请检查机身状态与指示灯' };
	}
	return null;
}

export function hintBannerClass(tone: DeviceHint['tone']): string {
	if (tone === 'warning') return 'border-amber-200/80 bg-amber-50/70 text-amber-800';
	if (tone === 'error') return 'border-red-200/80 bg-red-50/70 text-red-700';
	return 'border-neutral-200/80 bg-neutral-50 text-neutral-600';
}

export function ippUrl(path: string): string {
	return `ipp://localhost:8631${path}`;
}

export function jobStatusLabel(job: JobRow): string {
	if (job.state === 'Processing' && job.stage && jobStageLabels[job.stage]) {
		return jobStageLabels[job.stage];
	}
	return jobLabels[job.state] ?? job.state;
}

export function jobTagType(state: string): 'default' | 'info' | 'success' | 'warning' | 'error' {
	if (state === 'Completed') return 'success';
	if (state === 'Processing' || state === 'Pending') return 'info';
	if (state === 'Aborted') return 'error';
	return 'default';
}

export function jobProgressBarClass(state: string): string {
	if (state === 'Completed') return 'bg-emerald-500';
	if (state === 'Processing') return 'bg-blue-600';
	if (state === 'Aborted') return 'bg-red-500';
	return 'bg-neutral-400';
}

export function jobReasonText(job: JobRow): string {
	if (job.detail) return job.detail;
	if (job.state === 'Processing' && job.stage && jobStageReasons[job.stage]) {
		return jobStageReasons[job.stage];
	}
	return jobReasonLabels[job.reason] ?? job.reason;
}
