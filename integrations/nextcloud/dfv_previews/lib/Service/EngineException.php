<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Service;

/** Why dfv-server gave no answer that can be used. The code is its HTTP status, or 0 if there was none. */
class EngineException extends \RuntimeException {
}
