<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\AppInfo;

use OCA\DfvPreviews\Conversion\DfvConversionProvider;
use OCA\DfvPreviews\Listener\LoadViewerListener;
use OCA\DfvPreviews\Preview\DfvProvider;
use OCA\DfvPreviews\Service\Formats;
use OCA\DfvPreviews\Service\MimeTypes;
use OCA\DfvPreviews\Settings\AdminForm;
use OCA\DfvPreviews\SetupChecks\EngineCheck;
use OCA\Files\Event\LoadAdditionalScriptsEvent;
use OCA\Viewer\Event\LoadViewer;
use OCP\AppFramework\App;
use OCP\AppFramework\Bootstrap\IBootContext;
use OCP\AppFramework\Bootstrap\IBootstrap;
use OCP\AppFramework\Bootstrap\IRegistrationContext;

class Application extends App implements IBootstrap {
	public const APP_ID = 'dfv_previews';

	public function __construct() {
		parent::__construct(self::APP_ID);
	}

	/** Runs at every request, so it only reads what is in the settings and never asks the server. */
	public function register(IRegistrationContext $context): void {
		$context->registerDeclarativeSettings(AdminForm::class);
		$context->registerSetupCheck(EngineCheck::class);

		$this->getContainer()->get(MimeTypes::class)->teach();
		$formats = $this->getContainer()->get(Formats::class);
		if ($formats->types() === []) {
			return;
		}
		$context->registerPreviewProvider(DfvProvider::class, $formats->pattern());
		$context->registerFileConversionProvider(DfvConversionProvider::class);
		$context->registerEventListener(LoadViewer::class, LoadViewerListener::class);
		$context->registerEventListener(LoadAdditionalScriptsEvent::class, LoadViewerListener::class);
	}

	public function boot(IBootContext $context): void {
	}
}
