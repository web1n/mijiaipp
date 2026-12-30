import { computed, onMounted, onUnmounted, ref } from 'vue';
import { invokeTauri } from '../services/tauri';
import type { ActivePage, DiscoverySnapshot } from '../types';

export type ToastKind = 'info' | 'success' | 'warning' | 'error';
export type ToastNotifier = (kind: ToastKind, text: string) => void;

export function useAppController(notify: ToastNotifier) {
	const activePage = ref<ActivePage>('printers');
	const current = ref<DiscoverySnapshot | null>(null);
	const refreshing = ref(false);
	const selectedKey = ref<string | null>(null);

	let monitor: number | undefined;
	let reading = false;
	let lastSnapshotError: string | null = null;

	const ready = computed(() => current.value?.ready ?? false);
	const devices = computed(() => current.value?.devices ?? []);
	const jobs = computed(() => current.value?.jobs ?? []);
	const activeJobCount = computed(
		() =>
			jobs.value.filter(
				(job) =>
					job.state === 'Pending' || job.state === 'Held' || job.state === 'Processing',
			).length,
	);
	const selected = computed(
		() => devices.value.find((device) => device.key === selectedKey.value) ?? devices.value[0],
	);

	function reportSnapshotError(errorText: string | null): void {
		if (!errorText) {
			lastSnapshotError = null;
			return;
		}
		if (errorText !== lastSnapshotError) {
			lastSnapshotError = errorText;
			notify('error', errorText);
		}
	}

	async function readSnapshot(): Promise<void> {
		if (reading) return;
		reading = true;
		try {
			const snapshot = await invokeTauri('discovery_snapshot');
			current.value = snapshot;
			reportSnapshotError(snapshot.error);
		} catch (error) {
			reportSnapshotError(String(error));
		} finally {
			reading = false;
		}
	}

	async function refresh(): Promise<void> {
		if (refreshing.value) return;
		refreshing.value = true;
		try {
			await invokeTauri('refresh_devices');
			await readSnapshot();
		} catch (error) {
			notify('error', String(error));
		} finally {
			refreshing.value = false;
		}
	}

	function selectDevice(key: string): void {
		selectedKey.value = key;
	}

	onMounted(() => {
		void readSnapshot();
		monitor = window.setInterval(() => {
			void readSnapshot();
		}, 350);
	});

	onUnmounted(() => {
		window.clearInterval(monitor);
	});

	return {
		activePage,
		ready,
		devices,
		jobs,
		activeJobCount,
		selected,
		refreshing,
		refresh,
		selectDevice,
	};
}
