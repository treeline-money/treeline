// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';

// https://astro.build/config
export default defineConfig({
	// For the sitemap, and so that every page says what its address is.
	site: 'https://docs.treeline.money',
	// Pages that moved or were removed. Old URLs live on in search results,
	// AI assistants' answers and bookmarks, so keep them resolving.
	redirects: {
		'/integrations/mcp': '/ai-agents/mcp-server/',
		'/integrations/openclaw': '/ai-agents/#openclaw',
		'/ai-agents/openclaw': '/ai-agents/#openclaw',
		'/ai-agents/user-skills': '/ai-agents/query-cookbook/',
		'/ai-agents/claude-code': '/ai-agents/#claude-code',
	},
	integrations: [
		starlight({
			title: 'treeline',
			logo: {
				src: './src/assets/logo.svg',
			},
			social: [
				{ icon: 'github', label: 'GitHub', href: 'https://github.com/treeline-money/treeline' },
				{ icon: 'discord', label: 'Discord', href: 'https://discord.gg/EcNvBnSft5' },
			],
			customCss: ['./src/styles/custom.css'],
			components: {
				Head: './src/components/Head.astro',
			},
			sidebar: [
				{ label: 'Welcome', slug: 'index' },
				{
					label: 'Getting Started',
					items: [
						{ label: 'Installation', slug: 'getting-started/installation' },
						{ label: 'Quick Start', slug: 'getting-started/quick-start' },
						{ label: 'Importing Data', slug: 'getting-started/importing-data' },
					],
				},
				{
					label: 'AI',
					items: [
						{ label: 'Connect Your AI', slug: 'ai-agents' },
						{ label: 'Example Workflows', slug: 'ai-agents/example-workflows' },
						{ label: 'Query Cookbook', slug: 'ai-agents/query-cookbook' },
						{ label: 'Tools and MCP Server', slug: 'ai-agents/mcp-server' },
						{ label: 'CLI for Agents', slug: 'ai-agents/cli-for-agents' },
					],
				},
				{
					label: 'Desktop App',
					items: [
						{ label: 'Accounts', slug: 'desktop-app/accounts' },
						{ label: 'Transactions', slug: 'desktop-app/transactions' },
						{ label: 'Rules', slug: 'desktop-app/rules' },
						{ label: 'Query', slug: 'desktop-app/query' },
						{ label: 'Settings', slug: 'desktop-app/settings' },
					],
				},
				{ label: 'CLI', slug: 'cli' },
				{
					label: 'Plugins',
					items: [
						{ label: 'Overview', slug: 'plugins' },
						{ label: 'Creating Plugins', slug: 'plugins/creating-plugins' },
						{ label: 'SDK Reference', slug: 'plugins/sdk-reference' },
						{ label: 'Publishing', slug: 'plugins/publishing' },
					],
				},
				{
					label: 'Data Sources',
					items: [
						{ label: 'Bank Sync', slug: 'integrations/bank-sync' },
						{ label: 'CSV Import', slug: 'integrations/csv-import' },
					],
				},
				{
					label: 'Remote Access',
					items: [
						{ label: "What's a Hub?", slug: 'remote-access' },
						{ label: 'Run a Hub on Your Machine', slug: 'remote-access/on-your-machine' },
						{ label: 'Run an Always-On Hub', slug: 'remote-access/always-on' },
						{ label: 'Connect & Manage', slug: 'remote-access/connect' },
						{ label: 'Run Watch as a Service', slug: 'remote-access/watch-service' },
					],
				},
				{
					label: 'Reference',
					items: [
						{ label: 'Database Schema', slug: 'reference/database-schema' },
						{ label: 'Data Location', slug: 'reference/data-location' },
					],
				},
				{ label: 'Contributing', slug: 'contributing' },
			],
		}),
	],
});
