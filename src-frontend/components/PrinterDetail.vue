<script setup lang="ts">
import { computed, onUnmounted, ref } from 'vue';
import { NButton, NTag } from 'naive-ui';
import {
	backendPrinterLabel,
	batteryBarClass,
	deviceHint,
	deviceStatusLabel,
	deviceStatusType,
	hintBannerClass,
	ippUrl,
} from '../composables/deviceDisplay';
import type { DeviceRow } from '../types';

const props = defineProps<{
	device: DeviceRow;
}>();

const copiedField = ref<string | null>(null);
let copyTimer: number | undefined;

const hint = computed(() => deviceHint(props.device));

async function copyText(field: string, text: string): Promise<void> {
	try {
		await navigator.clipboard.writeText(text);
		copiedField.value = field;
		window.clearTimeout(copyTimer);
		copyTimer = window.setTimeout(() => {
			copiedField.value = null;
		}, 1500);
	} catch {
		// Ignore clipboard permission errors in restricted environments.
	}
}

onUnmounted(() => {
	window.clearTimeout(copyTimer);
});
</script>

<template>
	<div class="box-border min-w-0 overflow-y-auto bg-white p-6">
		<div
			class="flex flex-wrap items-center justify-between gap-4 border-0 border-b border-solid border-neutral-100 pb-5"
		>
			<div class="flex min-w-0 items-center gap-3.5">
				<div
					class="box-border flex h-11 w-11 shrink-0 items-center justify-center rounded-xl border border-solid"
					:class="
						device.online
							? 'border-blue-100 bg-blue-50/70 text-blue-600'
							: 'border-neutral-200/80 bg-neutral-50 text-neutral-500'
					"
					aria-hidden="true"
				>
					<svg
						viewBox="0 0 24 24"
						fill="none"
						class="h-5 w-5"
						stroke="currentColor"
						stroke-width="1.65"
						stroke-linecap="round"
						stroke-linejoin="round"
					>
						<path d="M7 8V4h10v4" />
						<rect x="4" y="8" width="16" height="8" rx="2" />
						<path d="M7 14h10v6H7v-6Z" />
					</svg>
				</div>
				<div class="min-w-0">
					<h1
						class="m-0 truncate text-[17px] font-semibold tracking-tight text-neutral-900"
						:title="device.name"
					>
						{{ device.name }}
					</h1>
					<div class="mt-1 flex flex-wrap items-center gap-2">
						<n-tag size="small" :bordered="false" :type="deviceStatusType(device)">
							{{ deviceStatusLabel(device) }}
						</n-tag>
						<span class="text-xs text-neutral-400">
							{{ backendPrinterLabel(device.backend) }}
						</span>
					</div>
				</div>
			</div>
		</div>

		<div
			v-if="hint"
			class="box-border mt-4 flex items-start gap-2.5 rounded-xl border border-solid px-3.5 py-2.5 text-xs leading-relaxed"
			:class="hintBannerClass(hint.tone)"
		>
			<svg
				viewBox="0 0 16 16"
				fill="none"
				class="mt-0.5 h-3.5 w-3.5 shrink-0 opacity-75"
				stroke="currentColor"
				stroke-width="1.5"
				aria-hidden="true"
			>
				<circle cx="8" cy="8" r="6.25" />
				<path d="M8 7.25v3.5" stroke-linecap="round" />
				<circle cx="8" cy="5.25" r="0.6" fill="currentColor" stroke="none" />
			</svg>
			<span>{{ hint.text }}</span>
		</div>

		<div v-if="device.battery !== null || device.firmware" class="mt-5 grid grid-cols-2 gap-3">
			<div
				v-if="device.battery !== null"
				class="box-border rounded-xl border border-solid border-neutral-200/80 bg-neutral-50/70 px-4 py-3"
			>
				<div class="text-xs text-neutral-500">电池电量</div>
				<div class="mt-1.5 flex items-baseline justify-between">
					<span
						class="text-xl font-semibold tracking-tight text-neutral-900 tabular-nums"
					>
						{{ device.battery }}%
					</span>
				</div>
				<div class="mt-2 h-1.5 w-full overflow-hidden rounded-full bg-neutral-200/80">
					<div
						class="h-full rounded-full transition-all"
						:class="batteryBarClass(device.battery)"
						:style="{
							width: `${Math.max(0, Math.min(100, device.battery))}%`,
						}"
					/>
				</div>
			</div>

			<div
				v-if="device.firmware"
				class="box-border rounded-xl border border-solid border-neutral-200/80 bg-neutral-50/70 px-4 py-3"
			>
				<div class="text-xs text-neutral-500">固件版本</div>
				<div class="mt-2 font-mono text-sm font-medium text-neutral-800">
					{{ device.firmware }}
				</div>
			</div>
		</div>

		<div v-if="device.ipp_path || device.address || device.serial_number" class="mt-5">
			<div class="mb-2 text-xs font-medium text-neutral-500">设备信息</div>
			<div
				class="box-border overflow-hidden rounded-xl border border-solid border-neutral-200/85 bg-neutral-50/40"
			>
				<div
					v-if="device.ipp_path"
					class="box-border px-4 py-3"
					:class="
						device.address || device.serial_number
							? 'border-0 border-b border-solid border-neutral-200/70'
							: ''
					"
				>
					<div class="flex items-center justify-between gap-2">
						<span class="text-xs text-neutral-500">IPP 地址</span>
						<n-button
							size="tiny"
							secondary
							@click="copyText('ipp', ippUrl(device.ipp_path))"
						>
							{{ copiedField === 'ipp' ? '已复制' : '复制' }}
						</n-button>
					</div>
					<div class="mt-1.5 break-all font-mono text-xs text-neutral-800">
						{{ ippUrl(device.ipp_path) }}
					</div>
				</div>

				<div
					v-if="device.address"
					class="box-border px-4 py-3"
					:class="
						device.serial_number
							? 'border-0 border-b border-solid border-neutral-200/70'
							: ''
					"
				>
					<div class="flex items-center justify-between gap-2">
						<span class="text-xs text-neutral-500">蓝牙地址</span>
						<n-button
							size="tiny"
							secondary
							@click="copyText('address', device.address)"
						>
							{{ copiedField === 'address' ? '已复制' : '复制' }}
						</n-button>
					</div>
					<div class="mt-1.5 break-all font-mono text-xs text-neutral-800">
						{{ device.address }}
					</div>
				</div>

				<div v-if="device.serial_number" class="box-border px-4 py-3">
					<div class="flex items-center justify-between gap-2">
						<span class="text-xs text-neutral-500">序列号</span>
						<n-button
							size="tiny"
							secondary
							@click="copyText('serial', device.serial_number)"
						>
							{{ copiedField === 'serial' ? '已复制' : '复制' }}
						</n-button>
					</div>
					<div class="mt-1.5 break-all font-mono text-xs text-neutral-800">
						{{ device.serial_number }}
					</div>
				</div>
			</div>
		</div>
	</div>
</template>
