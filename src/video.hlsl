cbuffer Settings {
 float4 originX;
 float4 deltaY;
 float4 color;
 float4 levels;
 float4 angles;
 float4 bounds;
};
Texture2D<float4> luma : register(t0);
Texture2D<float2> chroma : register(t1);
SamplerState linearClamp : register(s0);
float4 vs(uint id:SV_VertexID,out float3 dir:TEXCOORD):SV_Position {
 float2 st=float2((id<<1)&2,id&2);
 float2 uv=originX.xy+st.x*originX.zw+st.y*deltaY.xy;
 dir=float3(uv,1);
 if(color.x>0){
   float2 sn,cs;
   sincos(angles.xy,sn,cs);
   float2 ray=(2*uv-1)*float2(16.0/9,1)*tan(angles.z*.5);
   float y=cs.y*ray.y+sn.y;
   float z=cs.y-sn.y*ray.y;
   dir=float3(cs.x*ray.x+sn.x*z,y,cs.x*z-sn.x*ray.x);
 }
 return float4(st*float2(2,-2)+float2(-1,1),0,1);
}
float4 ps(float4 pos:SV_Position,float3 dir:TEXCOORD):SV_Target {
 float2 uv=dir.xy;
 if(color.x>0){
   if(dir.z<=0) return float4(0,0,0,1);
   uv=.5+float2(atan(dir.x/dir.z),atan(dir.y*rsqrt(dot(dir.xz,dir.xz))))/3.14159265;
   // One luma texel is half a chroma texel. Keep both filter footprints in-eye.
   uv=clamp(uv,bounds.xy,1-bounds.xy);
   uv.x=(uv.x+color.x-1)*.5;
 }
 uv*=deltaY.zw;
 float4 y=luma.SampleLevel(linearClamp,uv,0);
 if(color.y==0)return float4(y.rgb,1);
 float2 c=(chroma.SampleLevel(linearClamp,uv,0)-levels.z)*levels.w;
 float kr=color.y,kb=color.z;
 float2 rb=2*(1-float2(kr,kb))*c.yx;
 return float4((y.r-levels.x)*levels.y+float3(rb.x,-dot(rb,float2(kr,kb))/(1-kr-kb),rb.y),1);
}
