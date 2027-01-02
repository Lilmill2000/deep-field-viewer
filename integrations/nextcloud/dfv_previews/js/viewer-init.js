/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */
// Tells the Viewer which further types it can show. This is what registerHandler() of the npm
// package @nextcloud/viewer does. The alias makes the Viewer show them like any JPEG, by their
// preview, with its zoom, its swiping and its slide show.
(function() {
	const state = document.getElementById('initial-state-dfv_previews-types')
	if (!state) {
		return
	}
	const handler = {
		id: 'dfv_previews',
		group: 'media',
		mimes: [], // has to be there: the Viewer spreads it without looking
		mimesAliases: Object.fromEntries(JSON.parse(atob(state.value)).map((type) => [type, 'image/jpeg'])),
		// The Viewer uses the alias only for the pictures beside the one that was clicked. That one it
		// shows with this component, so it gets the Viewer's own for pictures.
		get component() {
			return window.OCA?.Viewer?.availableHandlers?.find((known) => known.id === 'images')?.component
				?? { name: 'DfvNoViewer', render: (make) => make('div') }
		},
	}
	window._oca_viewer_handlers ??= new Map()
	if (!window._oca_viewer_handlers.has(handler.id)) {
		window._oca_viewer_handlers.set(handler.id, handler)
	}
})()
