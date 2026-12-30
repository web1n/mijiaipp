<script setup lang="ts">
import {
	deviceStatusLabel,
	deviceSubtitle,
	statusDotClass,
	statusTextClass,
} from '../composables/deviceDisplay';
import type { DeviceRow } from '../types';

defineProps<{
	devices: DeviceRow[];
	selectedKey: string;
}>();

const emit = defineEmits<{
	select: [key: string];
}>();
</script>

<template>
	<aside
		class="box-border flex min-h-0 flex-col overflow-y-auto border-0 border-r border-solid border-neutral-200/90 bg-neutral-100/70 p-3"
		aria-label="设备列表"
	>
		<div class="mb-2 flex items-center justify-between px-2">
			<span class="text-xs font-medium text-neutral-500">可用设备</span>
			<span class="text-xs font-medium text-neutral-400 tabular-nums">
				{{ devices.length }}
			</span>
		</div>

		<div class="flex flex-col gap-1.5">
			<button
				v-for="device in devices"
				:key="device.key"
				type="button"
				:aria-pressed="selectedKey === device.key"
				class="box-border flex w-full cursor-pointer flex-col gap-1.5 rounded-xl border border-solid px-3 py-2.5 text-left font-sans transition-colors focus-visible:outline-2 focus-visible:outline-blue-600"
				:class="
					selectedKey === device.key
						? 'border-neutral-200/90 bg-white text-neutral-900 shadow-xs'
						: 'border-transparent bg-transparent text-neutral-700 hover:bg-white/60'
				"
				@click="emit('select', device.key)"
			>
				<div class="box-border flex min-w-0 items-center gap-2">
					<span
						class="h-2 w-2 shrink-0 rounded-full"
						:class="statusDotClass(device)"
						aria-hidden="true"
					/>
					<span
						class="min-w-0 flex-1 truncate text-[13px] font-medium"
						:title="device.name"
					>
						{{ device.name }}
					</span>
				</div>
				<div
					class="box-border flex min-w-0 items-center justify-between gap-2 pl-4 text-xs"
				>
					<span class="min-w-0 truncate text-neutral-400">
						{{ deviceSubtitle(device) }}
					</span>
					<span class="shrink-0 font-medium" :class="statusTextClass(device)">
						{{ deviceStatusLabel(device) }}
					</span>
				</div>
			</button>
		</div>
	</aside>
</template>
