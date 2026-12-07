import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import mermaid from 'astro-mermaid';
import starlightAurora from 'starlight-aurora';
import starlightOpenAPI, { createOpenAPISidebarGroup } from 'starlight-openapi';
import apiSidebar from './src/content/docs/reference/api/_sidebar.mjs';
import hugoRedirects from './src/integrations/hugo-redirects.mjs';
import redirects from './src/redirects.json' with { type: 'json' };
import { entries, group } from './src/sidebar.mjs';

// The Pages workflow sets DOCS_SITE and DOCS_BASE. On a pull request and
// locally they are empty, and the site is at /.
const site = process.env.DOCS_SITE || undefined;
const base = process.env.DOCS_BASE || '/';

// The plissken API pages; plissken writes their overview, reference/api/index.md.
// The group sits in the Reference list at the place of the old api.md page.
const api = { ...apiSidebar, label: 'API Reference', collapsed: true, order: 35 };

// The HTTP API specification: starlight-openapi renders public/openapi.json,
// the document `cloacina-server emit-openapi` writes, one page per operation.
// Its group sits in the Reference list after the HTTP API Reference page.
const httpApiSpec = createOpenAPISidebarGroup();
const reference = entries('reference', { 'reference/api': api }).flatMap((item) =>
	item.slug === 'reference/http-api' ? [item, httpApiSpec] : [item],
);

export default defineConfig({
	site,
	base,
	// Mermaid is one large chunk, loaded only on a page with a diagram.
	vite: { build: { chunkSizeWarningLimit: 4096 } },
	integrations: [
		// Before Starlight. Light diagrams in the light theme; dark diagrams in
		// the dark theme and in hyper (the default theme applies to every theme
		// that astro-mermaid does not know). The c4 values make room for the
		// label of a relation between two shapes of one row, and give the shapes
		// more of the page width (contributing/c4-diagrams.md).
		mermaid({
			theme: 'dark',
			autoTheme: true,
			mermaidConfig: { c4: { diagramMarginX: 20, diagramMarginY: 20, c4ShapeMargin: 80 } },
		}),
		starlight({
			title: 'Cloacina',
			description: 'One workflow orchestration engine, two ways to run it — embed it as a library or operate it as a service. For Rust and Python.',
			social: [{ icon: 'github', label: 'GitHub', href: 'https://github.com/colliery-io/cloacina' }],
			// Mermaid breaks the rows of a C4 diagram at `screen.availWidth`. On a
			// phone that gives one shape in each row, with lines through the shapes.
			// The script gives Mermaid the width of a desktop screen, so a diagram
			// has one layout on each device; diagrams.css lets a phone scroll it.
			head: [
				{
					tag: 'script',
					content:
						"try{var w=screen.availWidth;if(w<1440)Object.defineProperty(screen,'availWidth',{get:function(){return 1440},configurable:true})}catch(e){}",
				},
			],
			customCss: ['./src/styles/diagrams.css'],
			plugins: [
				starlightAurora({ hyper: true }),
				starlightOpenAPI([
					{
						base: 'reference/http-api-spec',
						schema: './public/openapi.json',
						sidebar: { label: 'HTTP API Specification', collapsed: true, group: httpApiSpec, operations: { badges: true } },
					},
				]),
			],
			sidebar: [
				{
					label: 'Tutorials',
					items: [group('tutorials/embed', 'Embed the Library'), group('tutorials/service', 'Run the Service')],
				},
				{
					label: 'How-to guides',
					items: [
						...entries('how-to').filter((i) => i.slug),
						group('how-to/embed', 'Embed the Library'),
						group('how-to/service', 'Run the Service'),
						group('how-to/workflows', 'Workflows'),
						group('how-to/computation-graphs', 'Computation Graphs'),
						group('how-to/constructors', 'Constructors & Providers'),
					],
				},
				{ label: 'Reference', items: [{ slug: 'reference', label: 'Overview' }, ...reference] },
				{
					label: 'Explanation',
					items: [
						...entries('explanation').filter((i) => i.slug),
						group('explanation/embed', 'Embed the Library'),
						group('explanation/service', 'Run the Service'),
						group('explanation/engine', 'Engine'),
						{ label: 'Primitives', collapsed: true, items: entries('explanation/primitives') },
					],
				},
				{ label: 'Contributing', items: [{ slug: 'contributing', label: 'Overview' }, ...entries('contributing')] },
			],
		}),
		// Hugo's empty tag list pages had addresses too.
		hugoRedirects({ ...redirects, 'tags/': '', 'tags/page/1/': '' }),
	],
});
