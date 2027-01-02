<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Service;

/** A finished picture from dfv-server. */
class EngineAnswer {
	/** @param resource $stream */
	public function __construct(
		public readonly mixed $stream,
		public readonly string $type,
		public readonly int $width,
		public readonly int $height,
	) {
	}
}
