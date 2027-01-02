<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Command;

use OCA\DfvPreviews\Service\EngineException;
use OCA\DfvPreviews\Service\Formats;
use OCA\DfvPreviews\Service\MimeTypes;
use Symfony\Component\Console\Command\Command;
use Symfony\Component\Console\Input\InputInterface;
use Symfony\Component\Console\Output\OutputInterface;

class Check extends Command {
	public function __construct(
		private Formats $formats,
		private MimeTypes $types,
	) {
		parent::__construct();
	}

	protected function configure(): void {
		$this->setName('dfv_previews:check')
			->setDescription('Ask dfv-server now what it opens, and give the files that are already there their types');
	}

	protected function execute(InputInterface $input, OutputInterface $output): int {
		try {
			$kept = $this->formats->refresh();
		} catch (EngineException $e) {
			$output->writeln('<error>dfv-server: ' . $e->getMessage() . '</error>');
			return 1;
		}
		$output->writeln("dfv-server {$kept['version']}, engine {$kept['engine']}, sandbox {$kept['sandbox']}");
		$output->writeln('opens ' . implode(', ', $kept['names']));
		$this->types->repair($output->writeln(...));
		return 0;
	}
}
