<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\SetupChecks;

use OCA\DfvPreviews\AppInfo\Application;
use OCA\DfvPreviews\Service\EngineClient;
use OCA\DfvPreviews\Service\EngineException;
use OCA\DfvPreviews\Service\Formats;
use OCP\IAppConfig;
use OCP\IL10N;
use OCP\SetupCheck\ISetupCheck;
use OCP\SetupCheck\SetupResult;

/** In the overview of the administration settings, which asks for it after the page is there. */
class EngineCheck implements ISetupCheck {
	public function __construct(
		private EngineClient $engine,
		private Formats $formats,
		private IAppConfig $config,
		private IL10N $l,
	) {
	}

	public function getCategory(): string {
		return 'dfv_previews';
	}

	public function getName(): string {
		return 'Deep Field Previews';
	}

	public function run(): SetupResult {
		if ($this->engine->url() === '') {
			return $this->config->getValueString(Application::APP_ID, 'url') === ''
				? SetupResult::info($this->l->t('The app does nothing until it has the address of a dfv-server.'))
				: SetupResult::error($this->l->t('The address of dfv-server isn\'t one: it has to look like http://dfv-server:8790.'));
		}
		try {
			$kept = $this->formats->refresh();
		} catch (EngineException $e) {
			return match ($e->getCode()) {
				401 => SetupResult::error($this->l->t('dfv-server refuses the token.')),
				0 => SetupResult::error($this->l->t('dfv-server can\'t be reached: %s', [$e->getMessage()])),
				default => SetupResult::error($this->l->t('dfv-server answers, but not as it should: %s', [$e->getMessage()])),
			};
		}
		$told = $this->l->t('dfv-server %1$s answers, sandbox: %2$s.', [$kept['version'], $kept['sandbox']]);
		return $kept['sandbox'] === 'full'
			? SetupResult::success($told)
			: SetupResult::warning($told . ' ' . $this->l->t('Without the whole sandbox a made-up picture could do more harm. Its log says what is missing.'));
	}
}
