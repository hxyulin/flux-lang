trait Convert { type Output; }
type Wrong = <u32 as (Convert)>::Output;
