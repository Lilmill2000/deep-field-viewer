<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\BackgroundJob;

use OCA\DfvPreviews\AppInfo\Application;
use OCA\DfvPreviews\Service\EngineException;
use OCA\DfvPreviews\Service\Failures;
use OCA\DfvPreviews\Service\Formats;
use OCA\DfvPreviews\Service\MimeTypes;
use OCP\AppFramework\Utility\ITimeFactory;
use OCP\BackgroundJob\TimedJob;
use Psr\Log\LoggerInterface;

/**
 * Asks the server what it opens: once a day, soon after the address or token changed, and
 * every hour while it doesn't answer. Looks every 5 minutes whether one of these is so.
 */
class AskServer extends TimedJob {
	public function __construct(
		ITimeFactory $time,
		private Formats $formats,
		private MimeTypes $types,
		private Failures $failures,
		private LoggerInterface $logger,
	) {
		parent::__construct($time);
		$this->setInterval(300);
	}

	protected function run($argument): void {
		if ($this->formats->due()) {
			$this->failures->forgetOld();
			try {
				$this->formats->refresh();
			} catch (EngineException $e) {
				$this->logger->warning('dfv-server could not be asked what it opens: ' . $e->getMessage(), ['app' => Application::APP_ID]);
			}
		}
		$this->types->repairIfNew();
	}
}
