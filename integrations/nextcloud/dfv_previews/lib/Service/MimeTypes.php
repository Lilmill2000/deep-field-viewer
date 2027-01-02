<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Service;

use OCA\DfvPreviews\AppInfo\Application;
use OCP\Files\IMimeTypeDetector;
use OCP\Files\IMimeTypeLoader;
use OCP\IAppConfig;

/** Tells Nextcloud the types of the endings that it doesn't know (.cr3, .jxl, .exr ...). */
class MimeTypes {
	public function __construct(
		private IMimeTypeDetector $detector,
		private IMimeTypeLoader $loader,
		private Formats $formats,
		private IAppConfig $config,
	) {
	}

	/** At every request. What the administrator put into mimetypemapping.json goes first. */
	public function teach(): void {
		$types = $this->formats->kept()['teach'] ?? [];
		// registerTypeArray isn't in the public interface. Without it those files stay as they are.
		if ($types === [] || !method_exists($this->detector, 'registerTypeArray')) {
			return;
		}
		// (Asked first also because it reads Nextcloud's own list only while it has no type at all.)
		$new = array_diff_key($types, $this->detector->getAllMappings());
		$this->detector->registerTypeArray(array_map(static fn (string $type): array => [$type], $new));
	}

	/**
	 * Gives the files that are already there their types. Goes through the whole file table once for each ending.
	 *
	 * @param ?callable(string): void $say
	 */
	public function repair(?callable $say = null): void {
		$this->teach();
		$types = $this->formats->kept()['teach'] ?? [];
		foreach (array_keys($types) as $extension) {
			$type = $this->detector->detectPath('a.' . $extension);
			$files = $type === 'application/octet-stream' ? 0 : $this->loader->updateFilecache((string)$extension, $this->loader->getId($type));
			if ($files > 0 && $say !== null) {
				$say(".$extension: $files files are $type now");
			}
		}
		$this->config->setValueArray(Application::APP_ID, 'repaired', $types, lazy: true);
	}

	/** Only if the list has changed since the last time. */
	public function repairIfNew(): void {
		if ($this->config->getValueArray(Application::APP_ID, 'repaired', lazy: true) !== ($this->formats->kept()['teach'] ?? [])) {
			$this->repair();
		}
	}
}
