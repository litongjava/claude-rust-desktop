import { expect, it } from 'vitest';
import { splitBranchTitle } from './sidebarModel';

it('strips the server branch suffix and flags the branch', () => {
  expect(splitBranchTitle('Abacus (branch)')).toEqual({ title: 'Abacus', branch: true });
  expect(splitBranchTitle('Abacus (branch) (branch)')).toEqual({ title: 'Abacus', branch: true });
  expect(splitBranchTitle('Abacus')).toEqual({ title: 'Abacus', branch: false });
  expect(splitBranchTitle(' (branch)')).toEqual({ title: ' (branch)', branch: false });
});
