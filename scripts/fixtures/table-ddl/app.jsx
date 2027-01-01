// SPDX-License-Identifier: Apache-2.0

import { useState } from 'react';
import { createRoot } from 'react-dom/client';
import '/src/i18n';
import '/src/index.css';
import { ConfirmHost } from '/src/components/Guard/ConfirmHost';
import { AlterTableModal } from '/src/components/Table/AlterTableModal';
import { CreateTableModal } from '/src/components/Table/CreateTableModal';

const params = new URLSearchParams(location.search);
const namespace = {
  database: params.get('database') ?? 'shop',
  schema: params.get('schema') || undefined,
};
const shared = {
  sessionId: params.get('session') ?? 'session',
  namespace,
  driver: params.get('driver') ?? 'postgres',
};

function Fixture() {
  const [isOpen, setIsOpen] = useState(true);
  const common = { ...shared, isOpen, onClose: () => setIsOpen(false) };
  return params.get('dialog') === 'create' ? (
    <CreateTableModal {...common} />
  ) : (
    <AlterTableModal {...common} tableName={params.get('table') ?? 'orders'} />
  );
}
createRoot(document.getElementById('root')).render(
  <>
    <Fixture />
    <ConfirmHost />
  </>
);
