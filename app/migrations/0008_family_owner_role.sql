-- 修复历史数据：家庭创建者在 family_members 里的角色应为 owner。
-- 旧版本出现过 owner_id 正确、成员角色却是 editor 的情况，导致前端显示“可编辑”，
-- 并让家庭管理按钮和实际权限判断不一致。
UPDATE family_members
SET role = 'owner'
WHERE role <> 'owner'
  AND user_id = (SELECT f.owner_id FROM families f WHERE f.id = family_members.family_id);
