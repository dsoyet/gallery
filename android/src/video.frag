#version 450
layout(push_constant) uniform Params {vec2 crop; vec2 angles; float fov; float eye;} pc;
layout(binding=0) uniform sampler2D movie;
layout(location=0) in vec3 ray;
layout(location=0) out vec4 color;
void main(){
    vec2 uv=ray.xy;
    if(pc.eye>0.){
        if(ray.z<=0.){color=vec4(0,0,0,1);return;}
        uv=.5+vec2(atan(ray.x/ray.z),atan(ray.y*inversesqrt(dot(ray.xz,ray.xz))))/3.14159265;
        uv.x=min(.5-pc.eye,uv.x*.5);
    }
    color=texture(movie,uv);
}
