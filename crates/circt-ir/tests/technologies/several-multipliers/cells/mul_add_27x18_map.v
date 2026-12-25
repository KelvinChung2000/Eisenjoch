module \$mul_add_27x18 #(
	parameter ADDEND = 0
) (
	input signed [26:0] A,
	input signed [17:0] B,
	input signed [47:0] C, CASCADE_IN,
	output signed [47:0] Y, CASCADE_OUT
);
	MAC27 #(.SOURCE(ADDEND)) _TECHMAP_REPLACE_ (
		.A(A), .B(B), .C(C), .PCIN(CASCADE_IN), .P(Y), .PCOUT(CASCADE_OUT)
	);
endmodule
