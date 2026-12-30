<script setup lang="ts">
import { NConfigProvider, NMessageProvider, type GlobalThemeOverrides } from 'naive-ui';
import AppView from './AppView.vue';

const themeOverrides: GlobalThemeOverrides = {
	common: {
		fontFamily:
			'-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif',
		fontFamilyMono:
			'ui-monospace, SFMono-Regular, "SF Mono", Menlo, Monaco, Consolas, monospace',
		primaryColor: '#2563eb',
		primaryColorHover: '#3b82f6',
		primaryColorPressed: '#1d4ed8',
		primaryColorSuppl: '#2563eb',
		infoColor: '#2563eb',
		infoColorHover: '#3b82f6',
		infoColorPressed: '#1d4ed8',
		successColor: '#16a34a',
		warningColor: '#d97706',
		errorColor: '#dc2626',
		textColorBase: '#171717',
		textColor1: '#171717',
		textColor2: '#404040',
		textColor3: '#737373',
		borderColor: '#e5e5e5',
		dividerColor: '#ececec',
		borderRadius: '8px',
		borderRadiusSmall: '6px',
	},
	Button: {
		borderRadiusSmall: '7px',
		borderRadiusTiny: '6px',
		colorSecondary: '#f3f4f6',
		colorSecondaryHover: '#e5e7eb',
		colorSecondaryPressed: '#d1d5db',
		textColorSecondary: '#262626',
	},
	Table: {
		thColor: '#fafafa',
		thTextColor: '#737373',
		thFontWeight: '500',
		tdColor: '#ffffff',
		tdColorHover: '#fafafa',
		borderColor: '#ededed',
		borderRadius: '10px',
	},
	Tag: {
		borderRadius: '6px',
	},
	Message: {
		borderRadius: '10px',
		padding: '10px 14px',
	},
};
</script>

<template>
	<n-config-provider :theme-overrides="themeOverrides">
		<n-message-provider placement="top" :max="3" :duration="4000" container-class="select-none">
			<AppView />
		</n-message-provider>
	</n-config-provider>
</template>
