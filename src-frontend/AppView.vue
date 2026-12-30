<script setup lang="ts">
import { useMessage } from 'naive-ui';
import HeaderBar from './components/HeaderBar.vue';
import JobsPanel from './components/JobsPanel.vue';
import PrintersPanel from './components/PrintersPanel.vue';
import { useAppController, type ToastNotifier } from './composables/useAppController';

const message = useMessage();

const showToast: ToastNotifier = (kind, text) => {
	message[kind](text, {
		closable: true,
		keepAliveOnHover: true,
	});
};

const {
	activePage,
	ready,
	devices,
	jobs,
	activeJobCount,
	selected,
	refreshing,
	refresh,
	selectDevice,
} = useAppController(showToast);
</script>

<template>
	<main
		class="box-border flex h-dvh flex-col overflow-hidden bg-white font-sans text-neutral-900 antialiased select-none"
		@contextmenu.prevent
		@dragstart.prevent
	>
		<HeaderBar
			v-model:active-page="activePage"
			:active-job-count="activeJobCount"
			:ready="ready"
			:refreshing="refreshing"
			@refresh="refresh"
		/>

		<PrintersPanel
			v-if="activePage === 'printers'"
			:ready="ready"
			:devices="devices"
			:selected="selected"
			@select="selectDevice"
		/>
		<JobsPanel v-else :jobs="jobs" />
	</main>
</template>
