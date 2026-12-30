<script setup lang="ts">
import { NEmpty, NSpin } from 'naive-ui';
import PrinterDetail from './PrinterDetail.vue';
import PrinterList from './PrinterList.vue';
import type { DeviceRow } from '../types';

defineProps<{
	ready: boolean;
	devices: DeviceRow[];
	selected: DeviceRow | undefined;
}>();

const emit = defineEmits<{
	select: [key: string];
}>();
</script>

<template>
	<section class="flex min-h-0 flex-1 bg-neutral-50" aria-label="打印机">
		<div
			v-if="!selected"
			class="flex flex-1 items-center justify-center bg-white p-6"
			role="status"
		>
			<n-empty v-if="ready" description="暂无打印机" />
			<div v-else class="flex flex-col items-center gap-3 text-center">
				<n-spin size="small" />
				<span class="text-sm font-medium text-neutral-600">正在加载打印机</span>
			</div>
		</div>

		<div v-else class="grid min-h-0 w-full grid-cols-[240px_minmax(0,1fr)] overflow-hidden">
			<PrinterList
				:devices="devices"
				:selected-key="selected.key"
				@select="emit('select', $event)"
			/>
			<PrinterDetail :device="selected" />
		</div>
	</section>
</template>
