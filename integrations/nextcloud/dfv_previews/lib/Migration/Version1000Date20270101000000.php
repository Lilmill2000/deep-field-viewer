<?php

declare(strict_types=1);

/**
 * SPDX-FileCopyrightText: 2027 Lilmill2000
 * SPDX-License-Identifier: AGPL-3.0-or-later
 */

namespace OCA\DfvPreviews\Migration;

use Closure;
use OCP\DB\ISchemaWrapper;
use OCP\DB\Types;
use OCP\Migration\IOutput;
use OCP\Migration\SimpleMigrationStep;

class Version1000Date20270101000000 extends SimpleMigrationStep {
	public function changeSchema(IOutput $output, Closure $schemaClosure, array $options): ?ISchemaWrapper {
		/** @var ISchemaWrapper $schema */
		$schema = $schemaClosure();
		if ($schema->hasTable('dfv_previews_failures')) {
			return null;
		}
		$table = $schema->createTable('dfv_previews_failures');
		$table->addColumn('file_id', Types::BIGINT, ['notnull' => true]);
		$table->addColumn('mtime', Types::BIGINT, ['notnull' => true, 'default' => 0]);
		$table->addColumn('engine', Types::STRING, ['notnull' => false, 'length' => 64, 'default' => '']);
		$table->addColumn('until', Types::BIGINT, ['notnull' => true, 'default' => 0]);
		$table->setPrimaryKey(['file_id']);
		return $schema;
	}
}
