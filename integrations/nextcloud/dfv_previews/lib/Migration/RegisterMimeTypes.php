<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Migration;

use OCA\DfvPreviews\Service\MimeTypes;
use OCP\Migration\IOutput;
use OCP\Migration\IRepairStep;

/** When the app is switched on (again) or updated: files that came in meanwhile have no type yet. */
class RegisterMimeTypes implements IRepairStep {
	public function __construct(
		private MimeTypes $types,
	) {
	}

	public function getName(): string {
		return 'Give pictures of the kinds that dfv-server opens their types';
	}

	public function run(IOutput $output): void {
		$this->types->repair($output->info(...));
	}
}
