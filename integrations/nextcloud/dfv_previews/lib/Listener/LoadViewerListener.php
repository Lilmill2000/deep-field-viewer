<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Listener;

use OCA\DfvPreviews\AppInfo\Application;
use OCA\DfvPreviews\Service\Formats;
use OCP\AppFramework\Services\IInitialState;
use OCP\EventDispatcher\Event;
use OCP\EventDispatcher\IEventListener;
use OCP\Util;

/** @template-implements IEventListener<Event> */
class LoadViewerListener implements IEventListener {
	public function __construct(
		private Formats $formats,
		private IInitialState $state,
	) {
	}

	public function handle(Event $event): void {
		$this->state->provideInitialState('types', $this->formats->viewerTypes());
		Util::addInitScript(Application::APP_ID, 'viewer-init');
	}
}
